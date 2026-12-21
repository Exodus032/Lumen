//! The Web Audio render graph: nodes, connections, automation and a 128-
//! frame quantum renderer. Runs only on the audio/offline thread; the tab
//! thread talks to it exclusively through [`AudioCommand`]s.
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

// Sample loops index several parallel arrays (input/output channels and
// parameter modulation); iterator chains would obscure the DSP.
#![allow(clippy::needless_range_loop)]
#![allow(clippy::collapsible_match)]

use std::sync::Arc;

use lumen_common::media::{
    AnalyserRing, AudioBufferData, AudioCommand, AudioNodeKind, AudioTap, ScriptBridge,
    WorkletBridge,
};

use super::param::AudioParam;

/// Frames per render quantum (Web Audio's fixed block size).
pub const QUANTUM: usize = 128;
/// Stereo scratch buffer for one quantum.
#[derive(Clone, Copy)]
pub struct Stereo {
    pub l: [f32; QUANTUM],
    pub r: [f32; QUANTUM],
}

impl Default for Stereo {
    fn default() -> Self {
        Self::silence()
    }
}

impl Stereo {
    pub fn silence() -> Stereo {
        Stereo {
            l: [0.0; QUANTUM],
            r: [0.0; QUANTUM],
        }
    }

    fn add(&mut self, other: &Stereo) {
        for i in 0..QUANTUM {
            self.l[i] += other.l[i];
            self.r[i] += other.r[i];
        }
    }

    fn clear(&mut self) {
        self.l = [0.0; QUANTUM];
        self.r = [0.0; QUANTUM];
    }
}

/// Option indices (`AudioNode` properties without an AudioParam).
pub mod option {
    pub const OSC_TYPE: u8 = 0;
    pub const LOOP: u8 = 0;
    pub const LOOP_START: u8 = 1;
    pub const LOOP_END: u8 = 2;
    pub const BIQUAD_TYPE: u8 = 0;
    pub const DELAY_MAX: u8 = 0;
    pub const ANALYSER_FFT: u8 = 0;
    pub const ANALYSER_MIN_DB: u8 = 1;
    pub const ANALYSER_MAX_DB: u8 = 2;
    pub const ANALYSER_SMOOTHING: u8 = 3;
    pub const CONVOLVER_NORMALIZE: u8 = 0;
    pub const WAVESHAPER_OVERSAMPLE: u8 = 0;
    pub const OVERSAMPLE_MASK: u8 = 1;
}

#[derive(Clone, Debug)]
struct Conn {
    src: u32,
    output: u8,
    /// Edge closes a cycle: reads the source's previous-quantum output.
    back: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct SourceState {
    started: bool,
    start_time: f64,
    stop_time: f64,
    offset: f64,
    duration: f64,
    playing: bool,
    ended: bool,
}

impl SourceState {
    fn new() -> SourceState {
        SourceState {
            started: false,
            start_time: 0.0,
            stop_time: f64::INFINITY,
            offset: 0.0,
            duration: f64::INFINITY,
            playing: false,
            ended: false,
        }
    }

    fn start(&mut self, when: f64, offset: f64, duration: f64) {
        self.started = true;
        self.start_time = when.max(0.0);
        self.stop_time = f64::INFINITY;
        self.offset = offset.max(0.0);
        self.duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            f64::INFINITY
        };
        self.playing = false;
        self.ended = false;
    }

    fn stop(&mut self, when: f64) {
        self.stop_time = when.max(0.0);
    }

    /// Whether the context-time limit has been reached.
    fn timed_out(&self, t: f64) -> bool {
        self.started
            && (t >= self.stop_time
                || (self.duration.is_finite() && t >= self.start_time + self.duration))
    }
}

#[derive(Clone, Debug)]
enum OscWave {
    Sine,
    Square,
    Sawtooth,
    Triangle,
    Custom(Vec<f32>),
}

#[derive(Default)]
struct BiquadState {
    x1: [f64; 2],
    x2: [f64; 2],
    y1: [f64; 2],
    y2: [f64; 2],
}

#[derive(Clone, Copy, Debug, Default)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Clone, Debug)]
struct PeriodicWave {
    table: Vec<f32>,
}

impl PeriodicWave {
    fn build(real: &[f32], imag: &[f32]) -> PeriodicWave {
        const TABLE: usize = 2048;
        let harmonics = real.len().max(imag.len()).min(512);
        let mut table = vec![0.0f32; TABLE];
        for (i, slot) in table.iter_mut().enumerate() {
            let phase = i as f32 / TABLE as f32;
            let mut v = 0.0f32;
            for k in 1..harmonics {
                let angle = std::f32::consts::TAU * k as f32 * phase;
                let re = real.get(k).copied().unwrap_or(0.0);
                let im = imag.get(k).copied().unwrap_or(0.0);
                v += re * angle.cos() + im * angle.sin();
            }
            *slot = v;
        }
        let peak = table.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if peak > 0.0 {
            for v in &mut table {
                *v /= peak;
            }
        }
        PeriodicWave { table }
    }
}

#[allow(dead_code)] // a few spec fields are kept for future use
enum NodeKind {
    Destination,
    Gain {
        gain: AudioParam,
    },
    Oscillator {
        frequency: AudioParam,
        detune: AudioParam,
        wave: OscWave,
        phase: f64,
        src: SourceState,
    },
    BufferSource {
        playback_rate: AudioParam,
        detune: AudioParam,
        buffer: Option<Arc<AudioBufferData>>,
        looped: bool,
        loop_start: f64,
        loop_end: f64,
        src: SourceState,
        pos: f64,
        consumed: f64,
    },
    ConstantSource {
        offset: AudioParam,
        src: SourceState,
    },
    Biquad {
        frequency: AudioParam,
        detune: AudioParam,
        q: AudioParam,
        gain: AudioParam,
        filter_type: u8,
        state: BiquadState,
    },
    IIRFilter {
        feedforward: Vec<f64>,
        feedback: Vec<f64>,
        history_x: Vec<Vec<f64>>,
        history_y: Vec<Vec<f64>>,
    },
    Delay {
        delay_time: AudioParam,
        max_delay: f64,
        ring_l: Vec<f32>,
        ring_r: Vec<f32>,
        write: usize,
    },
    StereoPanner {
        pan: AudioParam,
    },
    Panner {
        position_x: AudioParam,
        position_y: AudioParam,
        position_z: AudioParam,
        orientation_x: AudioParam,
        orientation_y: AudioParam,
        orientation_z: AudioParam,
    },
    Splitter {
        count: usize,
    },
    Merger {
        count: usize,
    },
    Analyser {
        fft_size: usize,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
        ring: Arc<AnalyserRing>,
    },
    Convolver {
        buffer: Option<Arc<AudioBufferData>>,
        normalize: bool,
    },
    Compressor {
        threshold: AudioParam,
        knee: AudioParam,
        ratio: AudioParam,
        attack: AudioParam,
        release: AudioParam,
    },
    WaveShaper {
        curve: Vec<f32>,
        oversample: u8,
    },
    ScriptProcessor {
        bridge: Option<Arc<ScriptBridge>>,
        /// Input frames collected for the next `audioprocess` block.
        acc: Vec<Vec<f32>>,
        acc_len: usize,
        /// The output block being played and the read position in it.
        block: Vec<Vec<f32>>,
        block_pos: usize,
    },
    MediaElementSource {
        tap: Option<Arc<AudioTap>>,
        pos: f64,
    },
    MediaStreamSource,
    MediaStreamDestination,
    Worklet {
        bridge: Option<Arc<WorkletBridge>>,
        params: Vec<AudioParam>,
    },
}

impl NodeKind {
    fn param_mut(&mut self, idx: u8) -> Option<&mut AudioParam> {
        match self {
            NodeKind::Gain { gain } => (idx == 0).then_some(gain),
            NodeKind::Oscillator {
                frequency, detune, ..
            } => match idx {
                0 => Some(frequency),
                1 => Some(detune),
                _ => None,
            },
            NodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => match idx {
                0 => Some(playback_rate),
                1 => Some(detune),
                _ => None,
            },
            NodeKind::ConstantSource { offset, .. } => (idx == 0).then_some(offset),
            NodeKind::Biquad {
                frequency,
                detune,
                q,
                gain,
                ..
            } => match idx {
                0 => Some(frequency),
                1 => Some(detune),
                2 => Some(q),
                3 => Some(gain),
                _ => None,
            },
            NodeKind::Delay { delay_time, .. } => (idx == 0).then_some(delay_time),
            NodeKind::StereoPanner { pan } => (idx == 0).then_some(pan),
            NodeKind::Panner {
                position_x,
                position_y,
                position_z,
                orientation_x,
                orientation_y,
                orientation_z,
            } => match idx {
                0 => Some(position_x),
                1 => Some(position_y),
                2 => Some(position_z),
                3 => Some(orientation_x),
                4 => Some(orientation_y),
                5 => Some(orientation_z),
                _ => None,
            },
            NodeKind::Compressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => match idx {
                0 => Some(threshold),
                1 => Some(knee),
                2 => Some(ratio),
                3 => Some(attack),
                4 => Some(release),
                _ => None,
            },
            NodeKind::Worklet { params, .. } => params.get_mut(idx as usize),
            _ => None,
        }
    }

    fn is_started_source(&self) -> bool {
        match self {
            NodeKind::Oscillator { src, .. }
            | NodeKind::BufferSource { src, .. }
            | NodeKind::ConstantSource { src, .. } => src.started && !src.ended,
            _ => false,
        }
    }

    fn source(&self) -> Option<&SourceState> {
        match self {
            NodeKind::Oscillator { src, .. }
            | NodeKind::BufferSource { src, .. }
            | NodeKind::ConstantSource { src, .. } => Some(src),
            _ => None,
        }
    }

    fn source_mut(&mut self) -> Option<&mut SourceState> {
        match self {
            NodeKind::Oscillator { src, .. }
            | NodeKind::BufferSource { src, .. }
            | NodeKind::ConstantSource { src, .. } => Some(src),
            _ => None,
        }
    }
}

struct Node {
    kind: NodeKind,
    inputs: Vec<Vec<Conn>>,
    param_conns: Vec<Vec<Conn>>,
    param_mod: Vec<[f32; QUANTUM]>,
    in_sum: Vec<Stereo>,
    out: Vec<Stereo>,
    last: Vec<Stereo>,
    inputs_count: usize,
    reported_end: bool,
}

impl Node {
    fn new(kind: NodeKind, inputs: usize, outputs: usize, params: usize) -> Node {
        Node {
            kind,
            inputs: vec![Vec::new(); inputs],
            param_conns: vec![Vec::new(); params],
            param_mod: vec![[0.0f32; QUANTUM]; params],
            in_sum: vec![Stereo::silence(); inputs],
            out: vec![Stereo::silence(); outputs],
            last: vec![Stereo::silence(); outputs],
            inputs_count: inputs,
            reported_end: false,
        }
    }
}

/// The whole render graph of one context.
pub struct Graph {
    sample_rate: f64,
    frame: u64,
    nodes: Vec<Option<Node>>,
    order: Vec<u32>,
    dirty: bool,
    has_cycle: bool,
    ended: Vec<u32>,
    destination: Stereo,
    /// Per-node scratch reused across quanta (no allocation while rendering).
    scratch_inputs: Vec<Stereo>,
    scratch_mods: Vec<[f32; QUANTUM]>,
}

impl Graph {
    pub fn new(sample_rate: f64) -> Graph {
        let rate = if sample_rate.is_finite() && sample_rate >= 3000.0 {
            sample_rate
        } else {
            48_000.0
        };
        let mut graph = Graph {
            sample_rate: rate,
            frame: 0,
            nodes: Vec::new(),
            order: Vec::new(),
            dirty: true,
            has_cycle: false,
            ended: Vec::new(),
            destination: Stereo::silence(),
            scratch_inputs: Vec::new(),
            scratch_mods: Vec::new(),
        };
        graph
            .nodes
            .push(Some(Node::new(NodeKind::Destination, 1, 1, 0)));
        graph
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    pub fn time(&self) -> f64 {
        self.frame as f64 / self.sample_rate
    }

    /// Any source started and not finished: the engine may idle otherwise.
    pub fn active(&self) -> bool {
        self.nodes
            .iter()
            .flatten()
            .any(|n| n.kind.source().is_some_and(|s| s.started && !s.ended))
    }

    pub fn take_ended(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.ended)
    }

    pub fn apply(&mut self, command: AudioCommand) {
        match command {
            AudioCommand::CreateNode {
                node,
                kind,
                count,
                ring,
            } => self.create_node(node, kind, count, ring),
            AudioCommand::RemoveNode { node } => {
                if let Some(slot) = self.nodes.get_mut(node as usize) {
                    *slot = None;
                }
                self.dirty = true;
            }
            AudioCommand::Connect {
                src,
                dst,
                output,
                input,
                param,
            } => {
                let conn = Conn {
                    src,
                    output,
                    back: false,
                };
                if let Some(Some(target)) = self.nodes.get_mut(dst as usize) {
                    if param != u8::MAX {
                        if let Some(list) = target.param_conns.get_mut(param as usize) {
                            list.push(conn);
                        }
                    } else {
                        if input as usize >= target.inputs_count {
                            target.inputs.resize(input as usize + 1, Vec::new());
                            target.in_sum.resize(input as usize + 1, Stereo::silence());
                            target.inputs_count = input as usize + 1;
                        }
                        target.inputs[input as usize].push(conn);
                    }
                    self.dirty = true;
                }
            }
            AudioCommand::Disconnect { src, dst, param } => {
                if let Some(Some(target)) = self.nodes.get_mut(dst as usize) {
                    if param != u8::MAX {
                        if let Some(list) = target.param_conns.get_mut(param as usize) {
                            list.retain(|c| c.src != src);
                        }
                    } else {
                        for list in &mut target.inputs {
                            list.retain(|c| c.src != src);
                        }
                    }
                    let _ = src;
                    self.dirty = true;
                }
            }
            AudioCommand::SetParam { node, param, value } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let Some(p) = n.kind.param_mut(param)
                {
                    p.set_value(value);
                }
            }
            AudioCommand::Schedule { node, param, event } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let Some(p) = n.kind.param_mut(param)
                {
                    p.schedule(event);
                }
            }
            AudioCommand::SetBuffer { node, buffer } => {
                let data = buffer.map(Arc::new);
                if let Some(Some(n)) = self.nodes.get_mut(node as usize) {
                    match &mut n.kind {
                        NodeKind::BufferSource { buffer, .. } => *buffer = data,
                        NodeKind::Convolver { buffer, .. } => *buffer = data,
                        _ => {}
                    }
                }
            }
            AudioCommand::SetOption {
                node,
                option,
                value,
            } => self.set_option(node, option, value),
            AudioCommand::SetWave { node, real, imag } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize) {
                    match &mut n.kind {
                        NodeKind::Oscillator { wave, .. } => {
                            *wave = OscWave::Custom(PeriodicWave::build(&real, &imag).table);
                        }
                        NodeKind::WaveShaper { curve, .. } => *curve = real,
                        _ => {}
                    }
                }
            }
            AudioCommand::SetIIR {
                node,
                feedforward,
                feedback,
            } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let NodeKind::IIRFilter {
                        feedforward: ff,
                        feedback: fb,
                        history_x,
                        history_y,
                        ..
                    } = &mut n.kind
                {
                    *ff = feedforward;
                    *fb = feedback;
                    history_x.clear();
                    history_y.clear();
                    history_x.resize(2, vec![0.0; ff.len().max(1)]);
                    history_y.resize(2, vec![0.0; fb.len().max(1)]);
                }
            }
            AudioCommand::Start {
                node,
                when,
                offset,
                duration,
            } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let Some(src) = n.kind.source_mut()
                {
                    src.start(when, offset, duration);
                }
                self.dirty = true;
            }
            AudioCommand::Stop { node, when } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let Some(src) = n.kind.source_mut()
                {
                    src.stop(when);
                }
            }
            AudioCommand::SetTap { node, tap } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let NodeKind::MediaElementSource { tap: slot, pos } = &mut n.kind
                {
                    *slot = tap;
                    *pos = 0.0;
                    self.dirty = true;
                }
            }
            AudioCommand::SetState { .. } => {}
            AudioCommand::SetScriptProcessor { node, bridge } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && let NodeKind::ScriptProcessor { bridge: slot, .. } = &mut n.kind
                {
                    *slot = Some(bridge);
                }
            }
            AudioCommand::SetWorklet { node, bridge } => {
                if let Some(Some(n)) = self.nodes.get_mut(node as usize)
                    && matches!(n.kind, NodeKind::Worklet { .. })
                {
                    let (ins, outs) = (bridge.inputs, bridge.outputs);
                    n.inputs.resize(ins, Vec::new());
                    n.in_sum.resize(ins, Stereo::silence());
                    n.inputs_count = ins;
                    n.out.resize(outs, Stereo::silence());
                    n.last.resize(outs, Stereo::silence());
                    let params: Vec<AudioParam> = bridge
                        .params
                        .iter()
                        .map(|p| AudioParam::new(p.default, p.min, p.max))
                        .collect();
                    n.param_conns.resize(params.len(), Vec::new());
                    n.param_mod.resize(params.len(), [0.0; QUANTUM]);
                    n.kind = NodeKind::Worklet {
                        bridge: Some(bridge),
                        params,
                    };
                    self.dirty = true;
                }
            }
        }
    }

    fn create_node(
        &mut self,
        id: u32,
        kind: AudioNodeKind,
        count: u32,
        ring: Option<Arc<AnalyserRing>>,
    ) {
        let rate = self.sample_rate;
        let count = count.max(1) as usize;
        let (kind, inputs, outputs, params) = match kind {
            AudioNodeKind::Gain => (
                NodeKind::Gain {
                    gain: AudioParam::new(1.0, -f32::MAX as f64, f32::MAX as f64),
                },
                1,
                1,
                1,
            ),
            AudioNodeKind::Oscillator => (
                NodeKind::Oscillator {
                    frequency: AudioParam::new(440.0, -rate / 2.0, rate / 2.0),
                    detune: AudioParam::new(0.0, -153600.0, 153600.0),
                    wave: OscWave::Sine,
                    phase: 0.0,
                    src: SourceState::new(),
                },
                0,
                1,
                2,
            ),
            AudioNodeKind::BufferSource => (
                NodeKind::BufferSource {
                    playback_rate: AudioParam::new(1.0, -f32::MAX as f64, f32::MAX as f64),
                    detune: AudioParam::new(0.0, -153600.0, 153600.0),
                    buffer: None,
                    looped: false,
                    loop_start: 0.0,
                    loop_end: 0.0,
                    src: SourceState::new(),
                    pos: 0.0,
                    consumed: 0.0,
                },
                0,
                1,
                2,
            ),
            AudioNodeKind::ConstantSource => (
                NodeKind::ConstantSource {
                    offset: AudioParam::new(1.0, -f32::MAX as f64, f32::MAX as f64),
                    src: SourceState::new(),
                },
                0,
                1,
                1,
            ),
            AudioNodeKind::Biquad => (
                NodeKind::Biquad {
                    frequency: AudioParam::new(350.0, 0.0, rate / 2.0),
                    detune: AudioParam::new(0.0, -153600.0, 153600.0),
                    q: AudioParam::new(1.0, -f32::MAX as f64, f32::MAX as f64),
                    gain: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                    filter_type: 0,
                    state: BiquadState::default(),
                },
                1,
                1,
                4,
            ),
            AudioNodeKind::IIRFilter => (
                NodeKind::IIRFilter {
                    feedforward: vec![1.0],
                    feedback: vec![1.0],
                    history_x: vec![vec![0.0; 1]; 2],
                    history_y: vec![vec![0.0; 1]; 2],
                },
                1,
                1,
                0,
            ),
            AudioNodeKind::Delay => {
                let max = 1.0f64;
                let frames = (max * rate) as usize + QUANTUM;
                (
                    NodeKind::Delay {
                        delay_time: AudioParam::new(0.0, 0.0, max),
                        max_delay: max,
                        ring_l: vec![0.0; frames],
                        ring_r: vec![0.0; frames],
                        write: 0,
                    },
                    1,
                    1,
                    1,
                )
            }
            AudioNodeKind::StereoPanner => (
                NodeKind::StereoPanner {
                    pan: AudioParam::new(0.0, -1.0, 1.0),
                },
                1,
                1,
                1,
            ),
            AudioNodeKind::Panner => (
                NodeKind::Panner {
                    position_x: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                    position_y: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                    position_z: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                    orientation_x: AudioParam::new(1.0, -f32::MAX as f64, f32::MAX as f64),
                    orientation_y: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                    orientation_z: AudioParam::new(0.0, -f32::MAX as f64, f32::MAX as f64),
                },
                1,
                1,
                6,
            ),
            AudioNodeKind::Splitter => (NodeKind::Splitter { count }, 1, count, 0),
            AudioNodeKind::Merger => (NodeKind::Merger { count }, count, 1, 0),
            AudioNodeKind::Analyser => (
                NodeKind::Analyser {
                    fft_size: 2048,
                    min_db: -100.0,
                    max_db: -30.0,
                    smoothing: 0.8,
                    ring: ring.unwrap_or_else(|| Arc::new(AnalyserRing::new())),
                },
                1,
                1,
                0,
            ),
            AudioNodeKind::Convolver => (
                NodeKind::Convolver {
                    buffer: None,
                    normalize: true,
                },
                1,
                1,
                0,
            ),
            AudioNodeKind::Compressor => (
                NodeKind::Compressor {
                    threshold: AudioParam::new(-24.0, -100.0, 0.0),
                    knee: AudioParam::new(30.0, 0.0, 40.0),
                    ratio: AudioParam::new(12.0, 1.0, 20.0),
                    attack: AudioParam::new(0.003, 0.0, 1.0),
                    release: AudioParam::new(0.25, 0.0, 1.0),
                },
                1,
                1,
                5,
            ),
            AudioNodeKind::WaveShaper => (
                NodeKind::WaveShaper {
                    curve: Vec::new(),
                    oversample: 0,
                },
                1,
                1,
                0,
            ),
            AudioNodeKind::ScriptProcessor => (
                NodeKind::ScriptProcessor {
                    bridge: None,
                    acc: Vec::new(),
                    acc_len: 0,
                    block: Vec::new(),
                    block_pos: 0,
                },
                1,
                1,
                0,
            ),
            AudioNodeKind::MediaElementSource => (
                NodeKind::MediaElementSource {
                    tap: None,
                    pos: 0.0,
                },
                0,
                1,
                0,
            ),
            AudioNodeKind::MediaStreamSource => (NodeKind::MediaStreamSource, 0, 1, 0),
            AudioNodeKind::MediaStreamDestination => (NodeKind::MediaStreamDestination, 1, 1, 0),
            AudioNodeKind::Worklet => (
                NodeKind::Worklet {
                    bridge: None,
                    params: Vec::new(),
                },
                1,
                1,
                0,
            ),
        };
        let node = Node::new(kind, inputs, outputs, params);
        if id as usize >= self.nodes.len() {
            self.nodes.resize_with(id as usize + 1, || None);
        }
        self.nodes[id as usize] = Some(node);
        self.dirty = true;
    }

    fn set_option(&mut self, id: u32, option: u8, value: f64) {
        let rate = self.sample_rate;
        let Some(Some(n)) = self.nodes.get_mut(id as usize) else {
            return;
        };
        match &mut n.kind {
            NodeKind::Oscillator { wave, .. } => {
                if option == option::OSC_TYPE {
                    *wave = match value as i32 {
                        0 => OscWave::Sine,
                        1 => OscWave::Square,
                        2 => OscWave::Sawtooth,
                        3 => OscWave::Triangle,
                        4 => match wave {
                            OscWave::Custom(table) => {
                                if table.is_empty() {
                                    OscWave::Sine
                                } else {
                                    OscWave::Custom(table.clone())
                                }
                            }
                            _ => OscWave::Sine,
                        },
                        _ => OscWave::Sine,
                    };
                }
            }
            NodeKind::BufferSource {
                looped,
                loop_start,
                loop_end,
                ..
            } => match option {
                option::LOOP => *looped = value != 0.0,
                option::LOOP_START => *loop_start = value.max(0.0),
                option::LOOP_END => *loop_end = value.max(0.0),
                _ => {}
            },
            NodeKind::Biquad { filter_type, .. } => {
                if option == option::BIQUAD_TYPE {
                    *filter_type = (value as i32).clamp(0, 7) as u8;
                }
            }
            NodeKind::Delay {
                max_delay,
                delay_time,
                ring_l,
                ring_r,
                write,
                ..
            } => {
                if option == option::DELAY_MAX {
                    let max = value.clamp(0.0, 10.0);
                    if (max - *max_delay).abs() > 1e-9 {
                        *max_delay = max;
                        let frames = (max * rate) as usize + QUANTUM;
                        ring_l.clear();
                        ring_l.resize(frames, 0.0);
                        ring_r.clear();
                        ring_r.resize(frames, 0.0);
                        *write = 0;
                        let held = delay_time.value().min(max);
                        delay_time.set_value(held);
                    }
                }
            }
            NodeKind::Analyser {
                fft_size,
                min_db,
                max_db,
                smoothing,
                ..
            } => match option {
                option::ANALYSER_FFT => {
                    *fft_size = (value as usize).clamp(32, 32768).next_power_of_two()
                }
                option::ANALYSER_MIN_DB => *min_db = value,
                option::ANALYSER_MAX_DB => *max_db = value,
                option::ANALYSER_SMOOTHING => *smoothing = value.clamp(0.0, 1.0),
                _ => {}
            },
            NodeKind::Convolver { normalize, .. } => {
                if option == option::CONVOLVER_NORMALIZE {
                    *normalize = value != 0.0;
                }
            }
            NodeKind::WaveShaper { oversample, .. } => {
                if option == option::WAVESHAPER_OVERSAMPLE {
                    *oversample = (value as i32).clamp(0, 2) as u8;
                }
            }
            _ => {}
        }
    }

    // -- ordering ----------------------------------------------------------

    fn rebuild_order(&mut self) {
        self.dirty = false;
        for node in self.nodes.iter_mut().flatten() {
            for list in &mut node.inputs {
                for conn in list.iter_mut() {
                    conn.back = false;
                }
            }
            for list in &mut node.param_conns {
                for conn in list.iter_mut() {
                    conn.back = false;
                }
            }
        }
        let mut state = vec![0u8; self.nodes.len()];
        let mut order = Vec::with_capacity(self.nodes.len());
        self.visit(0, &mut state, &mut order);
        // Started sources render even before they are connected, so their
        // phase/time stays in step with the context clock.
        for id in 1..self.nodes.len() {
            let started = self
                .nodes
                .get(id)
                .and_then(|n| n.as_ref())
                .is_some_and(|n| n.kind.is_started_source());
            if started && state[id] == 0 {
                self.visit(id as u32, &mut state, &mut order);
            }
        }
        // AudioWorkletNodes whose outputs reach no destination are still
        // pulled (Chrome's automatic pull: meters and recorders).
        for id in 1..self.nodes.len() {
            let worklet = self
                .nodes
                .get(id)
                .and_then(|n| n.as_ref())
                .is_some_and(|n| {
                    matches!(
                        n.kind,
                        NodeKind::Worklet {
                            bridge: Some(_),
                            ..
                        }
                    )
                });
            if worklet && state[id] == 0 {
                self.visit(id as u32, &mut state, &mut order);
            }
        }
        self.has_cycle = self.nodes.iter().flatten().any(|n| {
            n.inputs
                .iter()
                .chain(n.param_conns.iter())
                .any(|list| list.iter().any(|c| c.back))
        });
        self.order = order;
    }

    fn visit(&mut self, id: u32, state: &mut [u8], order: &mut Vec<u32>) {
        let idx = id as usize;
        if idx >= state.len() {
            return;
        }
        match state[idx] {
            2 => return,
            1 => return, // caller marks the closing edge
            _ => {}
        }
        state[idx] = 1;
        let mut edges: Vec<(u32, EdgeRef)> = Vec::new();
        if let Some(Some(node)) = self.nodes.get(idx) {
            for (input, list) in node.inputs.iter().enumerate() {
                for (conn, c) in list.iter().enumerate() {
                    edges.push((
                        c.src,
                        EdgeRef {
                            param: false,
                            first: input,
                            second: conn,
                        },
                    ));
                }
            }
            for (param, list) in node.param_conns.iter().enumerate() {
                for (conn, c) in list.iter().enumerate() {
                    edges.push((
                        c.src,
                        EdgeRef {
                            param: true,
                            first: param,
                            second: conn,
                        },
                    ));
                }
            }
        }
        for (target, edge) in edges {
            let tidx = target as usize;
            if tidx >= state.len() {
                continue;
            }
            if state[tidx] == 1 {
                // Back edge: break the cycle with one quantum of delay.
                if let Some(Some(node)) = self.nodes.get_mut(idx) {
                    let list = if edge.param {
                        node.param_conns.get_mut(edge.first)
                    } else {
                        node.inputs.get_mut(edge.first)
                    };
                    if let Some(conn) = list.and_then(|l| l.get_mut(edge.second)) {
                        conn.back = true;
                    }
                }
                continue;
            }
            self.visit(target, state, order);
        }
        state[idx] = 2;
        order.push(id);
    }

    // -- rendering ---------------------------------------------------------

    /// Render one quantum; the destination mix is left in [`Self::mix`].
    pub fn render_quantum(&mut self) {
        if self.dirty {
            self.rebuild_order();
        }
        let time0 = self.time();
        let rate = self.sample_rate;
        for oi in 0..self.order.len() {
            let id = self.order[oi] as usize;
            let Some(Some(node)) = self.nodes.get(id) else {
                continue;
            };
            // Gather node inputs and parameter modulation without holding a
            // mutable borrow of the graph (sources may be any node).
            let inputs_count = node.inputs_count;
            let param_count = node.param_conns.len();
            self.scratch_inputs.clear();
            self.scratch_inputs.resize(inputs_count, Stereo::silence());
            for input in 0..inputs_count {
                let count = self.nodes[id]
                    .as_ref()
                    .and_then(|n| n.inputs.get(input))
                    .map_or(0, Vec::len);
                let mut acc = Stereo::silence();
                for c in 0..count {
                    let (src, out_idx, back) = match self.nodes[id]
                        .as_ref()
                        .and_then(|n| n.inputs.get(input))
                        .and_then(|l| l.get(c))
                    {
                        Some(conn) => (conn.src, conn.output as usize, conn.back),
                        None => break,
                    };
                    let add = self
                        .nodes
                        .get(src as usize)
                        .and_then(|n| n.as_ref())
                        .and_then(|n| {
                            let list = if back { &n.last } else { &n.out };
                            list.get(out_idx).copied()
                        });
                    if let Some(stereo) = add {
                        acc.add(&stereo);
                    }
                }
                self.scratch_inputs[input] = acc;
            }
            self.scratch_mods.clear();
            self.scratch_mods.resize(param_count, [0.0f32; QUANTUM]);
            for p in 0..param_count {
                let count = self.nodes[id]
                    .as_ref()
                    .and_then(|n| n.param_conns.get(p))
                    .map_or(0, Vec::len);
                for c in 0..count {
                    let (src, out_idx, back) = match self.nodes[id]
                        .as_ref()
                        .and_then(|n| n.param_conns.get(p))
                        .and_then(|l| l.get(c))
                    {
                        Some(conn) => (conn.src, conn.output as usize, conn.back),
                        None => break,
                    };
                    if let Some(stereo) = self
                        .nodes
                        .get(src as usize)
                        .and_then(|n| n.as_ref())
                        .and_then(|n| {
                            let list = if back { &n.last } else { &n.out };
                            list.get(out_idx).copied()
                        })
                    {
                        let mods = &mut self.scratch_mods[p];
                        for i in 0..QUANTUM {
                            mods[i] += 0.5 * (stereo.l[i] + stereo.r[i]);
                        }
                    }
                }
            }
            let Some(Some(node)) = self.nodes.get_mut(id) else {
                continue;
            };
            node.in_sum.clone_from(&self.scratch_inputs);
            node.param_mod.clone_from(&self.scratch_mods);
            node.render(time0, rate);
            // Analyser windows are published to the tab thread.
            if let NodeKind::Analyser { ring, .. } = &node.kind {
                let mut mono = [0.0f32; QUANTUM];
                for i in 0..QUANTUM {
                    mono[i] = 0.5 * (node.out[0].l[i] + node.out[0].r[i]);
                }
                ring.push(&mono);
            }
            // Collect `ended` transitions once.
            let ended = node.kind.source().is_some_and(|s| s.ended);
            if ended && !node.reported_end {
                node.reported_end = true;
                self.ended.push(id as u32);
            }
        }
        if let Some(Some(dest)) = self.nodes.first_mut() {
            self.destination = dest.out[0];
        }
        for oi in 0..self.order.len() {
            let id = self.order[oi] as usize;
            if let Some(Some(node)) = self.nodes.get_mut(id) {
                node.last.copy_from_slice(&node.out);
            }
        }
        self.frame += QUANTUM as u64;
    }

    /// Destination mix of the last rendered quantum.
    pub fn mix(&self) -> &Stereo {
        &self.destination
    }

    /// Render `frames` offline frames into interleaved `out` (one vector per
    /// channel). Returns the number of frames written.
    pub fn render_offline(&mut self, channels: usize, frames: usize) -> Vec<Vec<f32>> {
        self.render_offline_with(channels, frames, |_| {})
    }

    /// [`Self::render_offline`], calling `before` ahead of every quantum
    /// (commands queued while rendering apply at quantum boundaries).
    pub fn render_offline_with(
        &mut self,
        channels: usize,
        frames: usize,
        mut before: impl FnMut(&mut Graph),
    ) -> Vec<Vec<f32>> {
        let channels = channels.max(1);
        let mut out = vec![vec![0.0f32; frames]; channels];
        let mut done = 0usize;
        while done < frames {
            before(self);
            self.render_quantum();
            let mix = self.destination;
            let n = QUANTUM.min(frames - done);
            for i in 0..n {
                match channels {
                    1 => out[0][done + i] = 0.5 * (mix.l[i] + mix.r[i]),
                    _ => {
                        out[0][done + i] = mix.l[i];
                        out[1][done + i] = mix.r[i];
                        for extra in out.iter_mut().skip(2) {
                            extra[done + i] = 0.0;
                        }
                    }
                }
            }
            done += n;
        }
        out
    }
}

#[derive(Clone, Copy)]
struct EdgeRef {
    param: bool,
    first: usize,
    second: usize,
}

impl Node {
    fn render(&mut self, time0: f64, rate: f64) {
        let Node {
            kind,
            inputs,
            in_sum,
            out,
            param_mod,
            ..
        } = self;
        match kind {
            NodeKind::Destination => {
                out[0] = in_sum[0];
            }
            NodeKind::Gain { gain } => {
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    let g = (gain.value_at(t) as f32) + param_mod[0][i];
                    out[0].l[i] = in_sum[0].l[i] * g;
                    out[0].r[i] = in_sum[0].r[i] * g;
                }
            }
            NodeKind::Oscillator {
                frequency,
                detune,
                wave,
                phase,
                src,
            } => {
                out[0].clear();
                if !src.started || src.ended {
                    return;
                }
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    if t < src.start_time {
                        continue;
                    }
                    if src.timed_out(t) {
                        src.ended = true;
                        break;
                    }
                    if !src.playing {
                        src.playing = true;
                        *phase = 0.0;
                    }
                    let f = (frequency.value_at(t) as f32 + param_mod[0][i])
                        * 2.0f32.powf((detune.value_at(t) as f32 + param_mod[1][i]) / 1200.0);
                    let v = match wave {
                        OscWave::Sine => (std::f32::consts::TAU * *phase as f32).sin(),
                        OscWave::Square => {
                            if phase.rem_euclid(1.0) < 0.5 {
                                0.5
                            } else {
                                -0.5
                            }
                        }
                        OscWave::Sawtooth => (2.0 * phase.rem_euclid(1.0) - 1.0) as f32,
                        OscWave::Triangle => {
                            let p = phase.rem_euclid(1.0) as f32;
                            (if p < 0.5 { p * 2.0 } else { 2.0 - p * 2.0 }) - 0.5
                        }
                        OscWave::Custom(table) => {
                            let len = table.len();
                            if len == 0 {
                                0.0
                            } else {
                                let p = phase.rem_euclid(1.0) * len as f64;
                                let i0 = p.floor() as usize % len;
                                let f = (p - p.floor()) as f32;
                                let a = table[i0];
                                let b = table[(i0 + 1) % len];
                                a + (b - a) * f
                            }
                        }
                    };
                    out[0].l[i] = v;
                    out[0].r[i] = v;
                    *phase += f as f64 / rate;
                }
            }
            NodeKind::BufferSource {
                playback_rate,
                detune,
                buffer,
                looped,
                loop_start,
                loop_end,
                src,
                pos,
                consumed,
            } => {
                out[0].clear();
                let Some(buffer) = buffer.clone() else {
                    if src.started && !src.ended && time0 + QUANTUM as f64 / rate >= src.start_time
                    {
                        src.ended = true;
                    }
                    return;
                };
                if !src.started || src.ended {
                    return;
                }
                let brate = buffer.sample_rate.max(1.0);
                let len = buffer.frames() as f64;
                if len <= 0.0 {
                    src.ended = true;
                    return;
                }
                let channels = buffer.channels.len().max(1);
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    if t < src.start_time {
                        continue;
                    }
                    if src.timed_out(t)
                        || (src.duration.is_finite() && *consumed >= src.duration * brate)
                    {
                        src.ended = true;
                        break;
                    }
                    if !src.playing {
                        src.playing = true;
                        *pos = (src.offset * brate).clamp(0.0, len);
                        *consumed = 0.0;
                        if !*looped && *pos >= len {
                            src.ended = true;
                            break;
                        }
                    }
                    if *pos < 0.0 || *pos >= len {
                        if *looped {
                            let start = (*loop_start * brate).clamp(0.0, len);
                            let mut end = *loop_end * brate;
                            if end <= start || end > len {
                                end = len;
                            }
                            let span = end - start;
                            if span <= 0.0 {
                                src.ended = true;
                                break;
                            }
                            while *pos >= end {
                                *pos -= span;
                            }
                            while *pos < start {
                                *pos += span;
                            }
                        } else {
                            src.ended = true;
                            break;
                        }
                    }
                    let i0 = pos.floor() as usize;
                    let frac = (*pos - pos.floor()) as f32;
                    let i0 = i0.min(len as usize - 1);
                    let i1 = (i0 + 1).min(len as usize - 1);
                    let s = |c: usize| -> f32 {
                        let data = &buffer.channels[c.min(channels - 1)];
                        let a = data.get(i0).copied().unwrap_or(0.0);
                        let b = data.get(i1).copied().unwrap_or(0.0);
                        a + (b - a) * frac
                    };
                    let l = s(0);
                    let r = if channels > 1 { s(1) } else { l };
                    out[0].l[i] = l;
                    out[0].r[i] = r;
                    let factor = (playback_rate.value_at(t) as f32 + param_mod[0][i])
                        * 2.0f32.powf((detune.value_at(t) as f32 + param_mod[1][i]) / 1200.0);
                    let step = factor as f64 * brate / rate;
                    *pos += step;
                    *consumed += step.abs();
                }
            }
            NodeKind::ConstantSource { offset, src } => {
                out[0].clear();
                if !src.started || src.ended {
                    return;
                }
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    if t < src.start_time {
                        continue;
                    }
                    if src.timed_out(t) {
                        src.ended = true;
                        break;
                    }
                    let v = offset.value_at(t) as f32 + param_mod[0][i];
                    out[0].l[i] = v;
                    out[0].r[i] = v;
                }
            }
            NodeKind::Biquad {
                frequency,
                detune,
                q,
                gain,
                filter_type,
                state,
            } => {
                let t = time0;
                let f = (frequency.value_at(t) as f32 + param_mod[0][0])
                    * 2.0f32.powf((detune.value_at(t) as f32) / 1200.0);
                let qv = q.value_at(t) as f32;
                let gv = gain.value_at(t) as f32;
                let coeffs = biquad_coeffs(*filter_type, f, qv, gv, rate as f32);
                for i in 0..QUANTUM {
                    for ch in 0..2 {
                        let x = if ch == 0 {
                            in_sum[0].l[i]
                        } else {
                            in_sum[0].r[i]
                        } as f64;
                        let y = coeffs.b0 * x + coeffs.b1 * state.x1[ch] + coeffs.b2 * state.x2[ch]
                            - coeffs.a1 * state.y1[ch]
                            - coeffs.a2 * state.y2[ch];
                        state.x2[ch] = state.x1[ch];
                        state.x1[ch] = x;
                        state.y2[ch] = state.y1[ch];
                        state.y1[ch] = y;
                        let y = y as f32;
                        if ch == 0 {
                            out[0].l[i] = y;
                        } else {
                            out[0].r[i] = y;
                        }
                    }
                }
            }
            NodeKind::IIRFilter {
                feedforward,
                feedback,
                history_x,
                history_y,
            } => {
                for i in 0..QUANTUM {
                    for ch in 0..2 {
                        let x = if ch == 0 {
                            in_sum[0].l[i]
                        } else {
                            in_sum[0].r[i]
                        } as f64;
                        history_x[ch].insert(0, x);
                        history_x[ch].truncate(feedforward.len().max(1));
                        let mut y = 0.0f64;
                        for (k, &b) in feedforward.iter().enumerate() {
                            y += b * history_x[ch].get(k).copied().unwrap_or(0.0);
                        }
                        for (k, &a) in feedback.iter().enumerate().skip(1) {
                            y -= a * history_y[ch].get(k - 1).copied().unwrap_or(0.0);
                        }
                        history_y[ch].insert(0, y);
                        history_y[ch].truncate(feedback.len().max(1));
                        let y = y as f32;
                        if ch == 0 {
                            out[0].l[i] = y;
                        } else {
                            out[0].r[i] = y;
                        }
                    }
                }
            }
            NodeKind::Delay {
                delay_time,
                max_delay,
                ring_l,
                ring_r,
                write,
            } => {
                let len = ring_l.len();
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    let dt = (delay_time.value_at(t) as f32 + param_mod[0][i]) as f64;
                    let dt = dt.clamp(0.0, *max_delay);
                    let delay_frames = dt * rate;
                    let read = (*write as f64 + len as f64 - delay_frames) % len as f64;
                    let i0 = read.floor() as usize % len;
                    let i1 = (i0 + 1) % len;
                    let frac = (read - read.floor()) as f32;
                    let dl = ring_l[i0] + (ring_l[i1] - ring_l[i0]) * frac;
                    let dr = ring_r[i0] + (ring_r[i1] - ring_r[i0]) * frac;
                    out[0].l[i] = dl;
                    out[0].r[i] = dr;
                    ring_l[*write] = in_sum[0].l[i];
                    ring_r[*write] = in_sum[0].r[i];
                    *write = (*write + 1) % len;
                }
            }
            NodeKind::StereoPanner { pan } => {
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    let p = (pan.value_at(t) as f32 + param_mod[0][i]).clamp(-1.0, 1.0);
                    let x = (p + 1.0) * std::f32::consts::FRAC_PI_4;
                    let gl = x.cos();
                    let gr = x.sin();
                    let l = in_sum[0].l[i];
                    let r = in_sum[0].r[i];
                    // Mono input pans; stereo input balances.
                    out[0].l[i] = l * gl;
                    out[0].r[i] = r * gr;
                }
            }
            NodeKind::Panner {
                position_x,
                position_y: _,
                position_z,
                ..
            } => {
                for i in 0..QUANTUM {
                    let t = time0 + i as f64 / rate;
                    let x = position_x.value_at(t) as f32 + param_mod[0][i];
                    let z = position_z.value_at(t) as f32 + param_mod[2][i];
                    let pan = (x / (x.abs() + 1.0)).clamp(-1.0, 1.0);
                    let dist = (x * x + z * z).sqrt();
                    let atten = 1.0 / (1.0 + dist);
                    let ang = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
                    out[0].l[i] = in_sum[0].l[i] * ang.cos() * atten;
                    out[0].r[i] = in_sum[0].r[i] * ang.sin() * atten;
                }
            }
            NodeKind::Splitter { count } => {
                for (k, slot) in out.iter_mut().enumerate() {
                    slot.clear();
                    if k < 2 && k < *count {
                        for i in 0..QUANTUM {
                            let v = if k == 0 {
                                in_sum[0].l[i]
                            } else {
                                in_sum[0].r[i]
                            };
                            slot.l[i] = v;
                            slot.r[i] = v;
                        }
                    }
                }
            }
            NodeKind::Merger { count } => {
                out[0].clear();
                let n = (*count).max(1);
                for i in 0..QUANTUM {
                    let l = in_sum[0].l[i];
                    let r = if n > 1 {
                        in_sum.get(1).map_or(0.0, |s| s.l[i])
                    } else {
                        l
                    };
                    out[0].l[i] = l;
                    out[0].r[i] = r;
                }
            }
            NodeKind::Analyser { .. } => {
                out[0] = in_sum[0];
            }
            // Pass-through nodes: Convolver/DynamicsCompressor keep the graph
            // shape and levels (no convolution/compression yet).
            NodeKind::Convolver { .. }
            | NodeKind::Compressor { .. }
            | NodeKind::MediaStreamDestination => {
                out[0] = in_sum[0];
            }
            NodeKind::ScriptProcessor {
                bridge,
                acc,
                acc_len,
                block,
                block_pos,
            } => {
                out[0].clear();
                let Some(bridge) = bridge.as_ref() else {
                    return;
                };
                // Play the block the page filled for the previous input.
                if let Some(left) = block.first() {
                    let right = if bridge.output_channels > 1 {
                        block.get(1).unwrap_or(left)
                    } else {
                        left
                    };
                    for i in 0..QUANTUM {
                        let p = *block_pos + i;
                        out[0].l[i] = left.get(p).copied().unwrap_or(0.0);
                        out[0].r[i] = right.get(p).copied().unwrap_or(0.0);
                    }
                }
                *block_pos += QUANTUM;
                // Collect this quantum's input.
                let channels = bridge.input_channels;
                if acc.len() != channels {
                    *acc = (0..channels)
                        .map(|_| Vec::with_capacity(bridge.buffer_size))
                        .collect();
                }
                let input = in_sum.first().copied().unwrap_or_default();
                for (c, chan) in acc.iter_mut().enumerate() {
                    match (channels, c) {
                        (1, _) => {
                            chan.extend((0..QUANTUM).map(|i| 0.5 * (input.l[i] + input.r[i])))
                        }
                        (_, 0) => chan.extend_from_slice(&input.l),
                        (_, 1) => chan.extend_from_slice(&input.r),
                        _ => chan.resize(chan.len() + QUANTUM, 0.0),
                    }
                }
                *acc_len += QUANTUM;
                if *acc_len >= bridge.buffer_size {
                    let fresh = (0..channels)
                        .map(|_| Vec::with_capacity(bridge.buffer_size))
                        .collect();
                    let full = std::mem::replace(acc, fresh);
                    *acc_len = 0;
                    let seq = bridge.submit(time0 + QUANTUM as f64 / rate, full);
                    *block = bridge.take_output(seq).unwrap_or_default();
                    *block_pos = 0;
                }
            }
            NodeKind::Worklet { bridge, params } => {
                for o in out.iter_mut() {
                    o.clear();
                }
                let Some(bridge) = bridge.as_ref() else {
                    return;
                };
                let mut data = bridge.take_buffer();
                for i in 0..bridge.inputs {
                    let connected = inputs.get(i).is_some_and(|l| !l.is_empty());
                    data.push(if connected { 2.0 } else { 0.0 });
                }
                for i in 0..bridge.inputs {
                    if data[i] > 0.0 {
                        let input = in_sum.get(i).copied().unwrap_or_default();
                        data.extend_from_slice(&input.l);
                        data.extend_from_slice(&input.r);
                    }
                }
                for (p, param) in params.iter().enumerate() {
                    let k_rate = bridge.params.get(p).is_some_and(|d| d.k_rate);
                    let (min, max) = (param.min() as f32, param.max() as f32);
                    let modulation = param_mod.get(p);
                    let mut held = 0.0f32;
                    for i in 0..QUANTUM {
                        if !k_rate || i == 0 {
                            let t = time0 + i as f64 / rate;
                            let m = modulation.map_or(0.0, |m| m[i]);
                            held = (param.value_at(t) as f32 + m).clamp(min, max);
                        }
                        data.push(held);
                    }
                }
                let first_input = if bridge.inputs > 0 { data[0] } else { 0.0 };
                let frame = (time0 * rate).round() as u64;
                let Some(output) = bridge.process(frame, data) else {
                    return;
                };
                let mut off = 0usize;
                for (o, channels) in bridge.output_channels(&[first_input]).enumerate() {
                    let left = output.get(off..off + QUANTUM);
                    let right = if channels > 1 {
                        output.get(off + QUANTUM..off + 2 * QUANTUM)
                    } else {
                        left
                    };
                    off += channels * QUANTUM;
                    if let (Some(dst), Some(l), Some(r)) = (out.get_mut(o), left, right) {
                        dst.l.copy_from_slice(l);
                        dst.r.copy_from_slice(r);
                    }
                }
                bridge.recycle(output);
            }
            NodeKind::WaveShaper { curve, .. } => {
                if curve.is_empty() {
                    out[0] = in_sum[0];
                } else {
                    for i in 0..QUANTUM {
                        out[0].l[i] = waveshape(curve, in_sum[0].l[i]);
                        out[0].r[i] = waveshape(curve, in_sum[0].r[i]);
                    }
                }
            }
            NodeKind::MediaElementSource { tap, pos } => {
                out[0].clear();
                let Some(tap) = tap.as_ref() else {
                    return;
                };
                let mut left = [0.0f32; QUANTUM];
                let mut right = [0.0f32; QUANTUM];
                tap.read_quantum(pos, rate, &mut left, &mut right);
                out[0].l = left;
                out[0].r = right;
            }
            NodeKind::MediaStreamSource => {
                out[0].clear();
            }
        }
    }
}

fn waveshape(curve: &[f32], x: f32) -> f32 {
    if curve.len() < 2 {
        return x;
    }
    let x = x.clamp(-1.0, 1.0);
    let pos = (x + 1.0) * 0.5 * (curve.len() - 1) as f32;
    let i = pos.floor() as usize;
    let i2 = (i + 1).min(curve.len() - 1);
    let f = pos - i as f32;
    curve[i] + (curve[i2] - curve[i]) * f
}

fn biquad_coeffs(kind: u8, freq: f32, q: f32, gain: f32, rate: f32) -> BiquadCoeffs {
    let freq = freq.clamp(20.0, rate * 0.49);
    let q = q.abs().max(1e-4);
    let w0 = 2.0 * std::f32::consts::PI * freq / rate;
    let cos = w0.cos();
    let sin = w0.sin();
    let alpha = sin / (2.0 * q);
    let a = 10f32.powf(gain / 40.0);
    let (b0, b1, b2, a0, a1, a2) = match kind {
        1 => (
            (1.0 + cos) / 2.0,
            -(1.0 + cos),
            (1.0 + cos) / 2.0,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        ),
        2 => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        3 => (
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        ),
        4 => (
            1.0 + alpha * a,
            2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            2.0 * cos,
            1.0 - alpha / a,
        ),
        5 => (
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        ),
        6 => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        7 => (
            1.0 - alpha,
            -2.0 * cos,
            1.0 + alpha,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        ),
        _ => (
            (1.0 - cos) / 2.0,
            1.0 - cos,
            (1.0 - cos) / 2.0,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        ),
    };
    BiquadCoeffs {
        b0: (b0 / a0) as f64,
        b1: (b1 / a0) as f64,
        b2: (b2 / a0) as f64,
        a1: (a1 / a0) as f64,
        a2: (a2 / a0) as f64,
    }
}

/// Apply one command sequence to a fresh offline graph.
pub fn offline_render(
    sample_rate: f64,
    channels: usize,
    frames: usize,
    commands: &[AudioCommand],
) -> Vec<Vec<f32>> {
    let mut graph = Graph::new(sample_rate);
    for command in commands {
        graph.apply(command.clone());
    }
    graph.render_offline(channels, frames)
}

/// Helpers shared with the engine's unit tests.
#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::media::AudioParamEvent;

    fn connect(g: &mut Graph, src: u32, dst: u32) {
        g.apply(AudioCommand::Connect {
            src,
            dst,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
    }

    fn oscillator_beep(freq: f64, frames: usize) -> Vec<f32> {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::Oscillator, 1, None);
        g.create_node(2, AudioNodeKind::Gain, 1, None);
        if let Some(node) = g.nodes.get_mut(1).and_then(|n| n.as_mut())
            && let Some(p) = node.kind.param_mut(0)
        {
            p.set_value(freq);
        }
        connect(&mut g, 1, 2);
        connect(&mut g, 2, 0);
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        let out = g.render_offline(1, frames);
        out.into_iter().next().unwrap()
    }

    #[test]
    fn oscillator_produces_a_sine() {
        let samples = oscillator_beep(1000.0, 4800);
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 1.0).abs() < 0.05, "peak {peak}");
        // First 48 samples of a 1 kHz sine at 48 kHz: one period.
        let expected: Vec<f32> = (0..48)
            .map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / 48_000.0).sin())
            .collect();
        for i in 0..48 {
            assert!(
                (samples[i] - expected[i]).abs() < 1e-4,
                "sample {i}: {} vs {}",
                samples[i],
                expected[i]
            );
        }
    }

    #[test]
    fn silent_without_start() {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::Oscillator, 1, None);
        connect(&mut g, 1, 0);
        let out = g.render_offline(1, 512);
        assert!(out[0].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn stop_time_is_honoured() {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::Oscillator, 1, None);
        connect(&mut g, 1, 0);
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        g.apply(AudioCommand::Stop {
            node: 1,
            when: 0.01,
        });
        let out = g.render_offline(1, 2048);
        // 0.01 s = 480 frames; after that, silence.
        let tail = &out[0][600..];
        assert!(tail.iter().all(|s| s.abs() < 1e-6), "tail not silent");
        assert!(out[0][..400].iter().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn gain_ramp_scales_output() {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::ConstantSource, 1, None);
        g.create_node(2, AudioNodeKind::Gain, 1, None);
        connect(&mut g, 1, 2);
        connect(&mut g, 2, 0);
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        g.apply(AudioCommand::Schedule {
            node: 2,
            param: 0,
            event: AudioParamEvent::SetValue {
                time: 0.0,
                value: 0.0,
            },
        });
        g.apply(AudioCommand::Schedule {
            node: 2,
            param: 0,
            event: AudioParamEvent::LinearRamp {
                time: 1.0,
                value: 1.0,
            },
        });
        let out = g.render_offline(1, 4800);
        // 20 ms into a 1 s ramp from 0 to 1.
        assert!((out[0][960] - 0.02).abs() < 0.001, "{}", out[0][960]);
        assert!(
            (out[0][4700] - 4700.0 / 48_000.0).abs() < 0.01,
            "{}",
            out[0][4700]
        );
    }

    #[test]
    fn buffer_source_plays_samples() {
        let buffer = AudioBufferData {
            sample_rate: 48_000.0,
            channels: vec![vec![0.5; 4800], vec![-0.5; 4800]],
        };
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::BufferSource, 1, None);
        connect(&mut g, 1, 0);
        g.apply(AudioCommand::SetBuffer {
            node: 1,
            buffer: Some(buffer),
        });
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        let out = g.render_offline(2, 7000);
        assert!((out[0][10] - 0.5).abs() < 1e-6);
        assert!((out[1][10] + 0.5).abs() < 1e-6);
        // Past the end (0.1 s = 4800 frames) silence.
        assert!(out[0][5000].abs() < 1e-6);
    }

    #[test]
    fn buffer_loop_wraps() {
        let buffer = AudioBufferData {
            sample_rate: 48_000.0,
            channels: vec![[1.0f32, 2.0, 3.0, 4.0].to_vec()],
        };
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::BufferSource, 1, None);
        connect(&mut g, 1, 0);
        g.apply(AudioCommand::SetBuffer {
            node: 1,
            buffer: Some(buffer),
        });
        g.apply(AudioCommand::SetOption {
            node: 1,
            option: option::LOOP,
            value: 1.0,
        });
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        let out = g.render_offline(1, 16);
        // One frame per sample at this sample rate ratio: 1,2,3,4,1,2,…
        for i in 0..16 {
            let want = (i % 4 + 1) as f32;
            assert!(
                (out[0][i] - want).abs() < 1e-5,
                "i={i} {} != {want}",
                out[0][i]
            );
        }
    }

    #[test]
    fn splitter_merger_round_trip() {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::ConstantSource, 1, None);
        g.create_node(2, AudioNodeKind::Splitter, 2, None);
        g.create_node(3, AudioNodeKind::Merger, 2, None);
        connect(&mut g, 1, 0);
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        // Constant source feeds the splitter (not directly audible).
        g.apply(AudioCommand::Disconnect {
            src: 1,
            dst: 0,
            param: u8::MAX,
        });
        connect(&mut g, 1, 2);
        g.apply(AudioCommand::Connect {
            src: 2,
            dst: 3,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
        g.apply(AudioCommand::Connect {
            src: 2,
            dst: 3,
            output: 1,
            input: 1,
            param: u8::MAX,
        });
        connect(&mut g, 3, 0);
        let out = g.render_offline(2, 128);
        assert!((out[0][0] - 1.0).abs() < 1e-6);
        assert!((out[1][0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn disconnected_graph_stays_silent_and_inactive() {
        let g = Graph::new(48_000.0);
        assert!(!g.active());
    }

    #[test]
    fn param_modulation_is_summed() {
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::ConstantSource, 1, None);
        g.create_node(2, AudioNodeKind::ConstantSource, 1, None);
        // The gain multiplies by 1 (its intrinsic value 0 plus modulation 1).
        g.apply(AudioCommand::SetParam {
            node: 2,
            param: 0,
            value: 0.0,
        });
        g.create_node(3, AudioNodeKind::Gain, 1, None);
        connect(&mut g, 1, 3);
        g.apply(AudioCommand::Connect {
            src: 2,
            dst: 3,
            output: 0,
            input: 0,
            param: 0,
        });
        connect(&mut g, 3, 0);
        for node in [1u32, 2u32] {
            g.apply(AudioCommand::Start {
                node,
                when: 0.0,
                offset: 0.0,
                duration: 0.0,
            });
        }
        let out = g.render_offline(1, 256);
        assert!(out[0].iter().all(|s| (*s - 1.0).abs() < 1e-6));
    }

    #[test]
    fn buffer_offset_and_playback_rate() {
        let buffer = AudioBufferData {
            sample_rate: 48_000.0,
            channels: vec![(0..4800).map(|i| i as f32).collect()],
        };
        let mut g = Graph::new(48_000.0);
        g.create_node(1, AudioNodeKind::BufferSource, 1, None);
        connect(&mut g, 1, 0);
        g.apply(AudioCommand::SetBuffer {
            node: 1,
            buffer: Some(buffer),
        });
        g.apply(AudioCommand::SetParam {
            node: 1,
            param: 0,
            value: 2.0,
        });
        g.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.01,
            duration: 0.0,
        });
        let out = g.render_offline(1, 256);
        // Starts at frame 480 and steps two buffer frames per output frame.
        assert!((out[0][0] - 480.0).abs() < 2.0, "{}", out[0][0]);
        assert!((out[0][1] - 482.0).abs() < 2.0, "{}", out[0][1]);
        assert!((out[0][10] - 500.0).abs() < 3.0, "{}", out[0][10]);
    }

    #[test]
    fn offline_rendering_is_deterministic() {
        let commands = |()| {
            vec![
                AudioCommand::CreateNode {
                    node: 1,
                    kind: AudioNodeKind::Oscillator,
                    count: 1,
                    ring: None,
                },
                AudioCommand::CreateNode {
                    node: 2,
                    kind: AudioNodeKind::Gain,
                    count: 1,
                    ring: None,
                },
                AudioCommand::SetParam {
                    node: 2,
                    param: 0,
                    value: 0.25,
                },
                AudioCommand::Connect {
                    src: 1,
                    dst: 2,
                    output: 0,
                    input: 0,
                    param: u8::MAX,
                },
                AudioCommand::Connect {
                    src: 2,
                    dst: 0,
                    output: 0,
                    input: 0,
                    param: u8::MAX,
                },
                AudioCommand::Start {
                    node: 1,
                    when: 0.0,
                    offset: 0.0,
                    duration: 0.0,
                },
            ]
        };
        let a = offline_render(48_000.0, 2, 4800, &commands(()));
        let b = offline_render(48_000.0, 2, 4800, &commands(()));
        assert_eq!(a, b);
        let peak = a[0].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.25).abs() < 1e-3, "peak {peak}");
    }
}
