//! The audio thread must not wait for the heap: once a graph runs, rendering
//! a quantum allocates and frees nothing, not even when nodes go.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use lumen_common::media::{AudioBufferData, AudioCommand, AudioNodeKind, AudioParamEvent};
use lumen_media::webaudio::convolver::Reverb;
use lumen_media::webaudio::graph::{Graph, Prepared, option};

struct Counting;

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    let _ = CALLS.try_with(|c| c.set(c.get() + 1));
}

// SAFETY: forwards to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn connect(g: &mut Graph, src: u32, output: u8, dst: u32, input: u8, param: u8) {
    g.apply(AudioCommand::Connect {
        src,
        dst,
        output,
        input,
        param,
    });
}

/// Sources that end and nodes the page dropped are handed to the receiver;
/// the audio thread neither frees them nor allocates for that.
#[test]
fn freeing_nodes_does_not_touch_the_heap() {
    let (mut g, reports) = Graph::reporting(48_000.0);
    for i in 0..500 {
        let (source, gain) = (2 * i + 1, 2 * i + 2);
        for (node, kind) in [
            (source, AudioNodeKind::ConstantSource),
            (gain, AudioNodeKind::Gain),
        ] {
            g.apply(AudioCommand::CreateNode {
                node,
                kind,
                count: 1,
                ring: None,
            });
        }
        connect(&mut g, source, 0, gain, 0, u8::MAX);
        connect(&mut g, gain, 0, 0, 0, u8::MAX);
        g.apply(AudioCommand::Start {
            node: source,
            when: 0.0,
            offset: 0.0,
            duration: None,
        });
        g.apply(AudioCommand::Stop {
            node: source,
            when: 0.01 + i as f64 * 1e-4,
        });
    }
    for _ in 0..2 {
        g.render_quantum();
    }
    let before = CALLS.get();
    for node in 1..=1000 {
        g.apply(AudioCommand::ReleaseNode { node });
    }
    let (mut calls, mut freed) = (CALLS.get() - before, 0);
    for _ in 0..1000 {
        let before = CALLS.get();
        g.render_quantum();
        calls += CALLS.get() - before;
        freed += reports.try_iter().filter(|r| r.free).count();
    }
    assert_eq!(freed, 1000);
    assert_eq!(calls, 0, "heap calls while freeing 1000 nodes");
}

#[test]
fn rendering_does_not_touch_the_heap() {
    use AudioNodeKind::*;
    const RATE: f64 = 48_000.0;
    let mut g = Graph::new(RATE);
    // Every node type in one chain, with automation and modulation running.
    let chain = [
        BufferSource,
        Gain,
        Biquad,
        Delay,
        StereoPanner,
        Panner,
        WaveShaper,
        Convolver,
        Compressor,
        IIRFilter,
        Splitter,
        Merger,
        Analyser,
    ];
    for (i, kind) in chain.into_iter().enumerate() {
        g.apply(AudioCommand::CreateNode {
            node: i as u32 + 1,
            kind,
            count: 2,
            ring: None,
        });
    }
    for i in 1..chain.len() as u32 {
        connect(&mut g, i, 0, i + 1, 0, u8::MAX);
    }
    connect(&mut g, 11, 1, 12, 1, u8::MAX);
    connect(&mut g, chain.len() as u32, 0, 0, 0, u8::MAX);
    let lfo = 20;
    g.apply(AudioCommand::CreateNode {
        node: lfo,
        kind: Oscillator,
        count: 1,
        ring: None,
    });
    connect(&mut g, lfo, 0, 2, 0, 0);
    connect(&mut g, lfo, 0, 3, 0, 0);
    g.apply(AudioCommand::SetBuffer {
        node: 1,
        buffer: Some(AudioBufferData {
            sample_rate: 44_100.0,
            channels: vec![(0..9000).map(|i| (i as f32 * 0.1).sin()).collect(); 6],
        }),
    });
    g.apply(AudioCommand::SetOption {
        node: 1,
        option: option::LOOP,
        value: 1.0,
    });
    g.apply(AudioCommand::SetCurve {
        node: 7,
        curve: vec![-1.0, 0.0, 0.8],
    });
    g.apply(AudioCommand::SetOption {
        node: 7,
        option: option::WAVESHAPER_OVERSAMPLE,
        value: 2.0,
    });
    let response = vec![vec![0.1; 3000]; 4];
    g.install(
        8,
        Prepared::Reverb(Reverb::new(&response, RATE, true).map(Box::new)),
    );
    for (node, target) in [(4, 0.02), (5, 0.7), (6, 3.0)] {
        g.apply(AudioCommand::Schedule {
            node,
            param: 0,
            event: AudioParamEvent::SetTarget {
                time: 0.0,
                target,
                time_constant: 0.5,
            },
        });
    }
    for node in [1, lfo] {
        g.apply(AudioCommand::Start {
            node,
            when: 0.0,
            offset: 0.0,
            duration: None,
        });
    }
    for _ in 0..200 {
        g.render_quantum();
    }
    let before = CALLS.get();
    let mut peak = 0.0f32;
    for _ in 0..5000 {
        g.render_quantum();
        let block = &g.mix().blocks()[0];
        peak = block.iter().fold(peak, |m, v| m.max(v.abs()));
    }
    let calls = CALLS.get() - before;
    assert!(peak > 0.001, "the chain is silent");
    assert_eq!(calls, 0, "heap calls in 5000 quanta");
}
