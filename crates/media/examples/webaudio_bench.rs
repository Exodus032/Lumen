//! CPU time per 128-frame quantum of typical Web Audio graphs:
//! `cargo run --release -p lumen-media --example webaudio_bench`.

use std::hint::black_box;
use std::time::Instant;

use lumen_common::media::{AudioBufferData, AudioCommand, AudioNodeKind};
use lumen_media::webaudio::graph::{Graph, option};

const RATE: f64 = 48_000.0;
const QUANTA: usize = 20_000;
const ROUNDS: usize = 9;

struct Build {
    graph: Graph,
    next: u32,
}

impl Build {
    fn new() -> Build {
        Build {
            graph: Graph::new(RATE),
            next: 1,
        }
    }

    fn node(&mut self, kind: AudioNodeKind) -> u32 {
        let node = self.next;
        self.next += 1;
        self.graph.apply(AudioCommand::CreateNode {
            node,
            kind,
            count: 1,
            ring: None,
        });
        node
    }

    fn param(&mut self, node: u32, param: u8, value: f64) {
        self.graph
            .apply(AudioCommand::SetParam { node, param, value });
    }

    fn connect(&mut self, src: u32, dst: u32) {
        self.graph.apply(AudioCommand::Connect {
            src,
            dst,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
    }

    fn start(&mut self, node: u32) {
        self.graph.apply(AudioCommand::Start {
            node,
            when: 0.0,
            offset: 0.0,
            duration: None,
        });
    }

    fn looped_buffer(&mut self, seed: usize) -> u32 {
        let node = self.node(AudioNodeKind::BufferSource);
        let channel = |c: usize| {
            (0..48_000)
                .map(|i| (((i * 7919 + c * 31 + seed * 131) % 2000) as f32 / 1000.0 - 1.0) * 0.1)
                .collect()
        };
        self.graph.apply(AudioCommand::SetBuffer {
            node,
            buffer: Some(AudioBufferData {
                sample_rate: RATE,
                channels: vec![channel(0), channel(1)],
            }),
        });
        self.graph.apply(AudioCommand::SetOption {
            node,
            option: option::LOOP,
            value: 1.0,
        });
        self.start(node);
        node
    }
}

/// Six stereo voices (looped buffer, gain, stereo panner), two oscillator
/// voices and a filtered, delayed master with an analyser.
fn stereo_mix() -> Graph {
    let mut b = Build::new();
    let master = b.node(AudioNodeKind::Gain);
    b.param(master, 0, 0.8);
    for i in 0..6 {
        let source = b.looped_buffer(i);
        let gain = b.node(AudioNodeKind::Gain);
        b.param(gain, 0, 0.5);
        let pan = b.node(AudioNodeKind::StereoPanner);
        b.param(pan, 0, i as f64 / 5.0 - 0.5);
        b.connect(source, gain);
        b.connect(gain, pan);
        b.connect(pan, master);
    }
    for i in 0..2 {
        let osc = b.node(AudioNodeKind::Oscillator);
        b.param(osc, 0, 220.0 * (i + 1) as f64);
        let gain = b.node(AudioNodeKind::Gain);
        b.param(gain, 0, 0.1);
        b.connect(osc, gain);
        b.connect(gain, master);
        b.start(osc);
    }
    let filter = b.node(AudioNodeKind::Biquad);
    b.param(filter, 0, 4000.0);
    let delay = b.node(AudioNodeKind::Delay);
    b.param(delay, 0, 0.25);
    let wet = b.node(AudioNodeKind::Gain);
    b.param(wet, 0, 0.3);
    let analyser = b.node(AudioNodeKind::Analyser);
    b.connect(master, filter);
    b.connect(filter, analyser);
    b.connect(filter, delay);
    b.connect(delay, wet);
    b.connect(wet, analyser);
    b.connect(analyser, 0);
    b.graph
}

/// One stereo buffer through one gain.
fn single_voice() -> Graph {
    let mut b = Build::new();
    let source = b.looped_buffer(0);
    let gain = b.node(AudioNodeKind::Gain);
    b.param(gain, 0, 0.5);
    b.connect(source, gain);
    b.connect(gain, 0);
    b.graph
}

/// The single voice after 20,000 short effects (oscillator, gain) the page
/// did not keep.
fn after_effects() -> Graph {
    let mut b = Build {
        graph: single_voice(),
        next: 3,
    };
    let mut free = Vec::new();
    for i in 0..20_000 {
        let mut node = |b: &mut Build, kind| match free.pop() {
            Some(node) => {
                b.graph.apply(AudioCommand::CreateNode {
                    node,
                    kind,
                    count: 1,
                    ring: None,
                });
                node
            }
            None => b.node(kind),
        };
        let osc = node(&mut b, AudioNodeKind::Oscillator);
        let gain = node(&mut b, AudioNodeKind::Gain);
        b.connect(osc, gain);
        b.connect(gain, 2);
        b.start(osc);
        b.graph.apply(AudioCommand::Stop {
            node: osc,
            when: (i + 2) as f64 * 128.0 / RATE,
        });
        b.graph.apply(AudioCommand::ReleaseNode { node: osc });
        b.graph.apply(AudioCommand::ReleaseNode { node: gain });
        b.graph.render_quantum();
        free.extend(b.graph.take_reports().filter(|r| r.free).map(|r| r.node));
    }
    assert!(b.next < 400, "{} node ids", b.next);
    b.graph
}

fn measure(name: &str, build: fn() -> Graph) {
    let mut best = f64::INFINITY;
    let mut all = Vec::new();
    for _ in 0..ROUNDS {
        let mut graph = build();
        for _ in 0..1000 {
            graph.render_quantum();
        }
        let start = Instant::now();
        for _ in 0..QUANTA {
            graph.render_quantum();
        }
        let ns = start.elapsed().as_nanos() as f64 / QUANTA as f64;
        let mix = black_box(graph.mix());
        let audible = |b: &[f32; 128]| b.iter().any(|v| v.abs() > 1e-3);
        assert!(mix.blocks().iter().all(audible), "{name} is silent");
        best = best.min(ns);
        all.push(ns);
    }
    all.sort_by(f64::total_cmp);
    println!(
        "{name}: best {best:.0} ns, median {:.0} ns per quantum",
        all[ROUNDS / 2]
    );
}

fn main() {
    measure("stereo mix (6 voices, 2 oscillators, master)", stereo_mix);
    measure("single stereo voice", single_voice);
    measure("single stereo voice after 20,000 effects", after_effects);
}
