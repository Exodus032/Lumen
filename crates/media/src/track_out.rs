//! Rendered sound as 48 kHz blocks for a track: what reaches a
//! `MediaStreamAudioDestinationNode`, what a captured media element plays.

use std::sync::Arc;

use lumen_common::tracks::{AUDIO_BLOCK, AUDIO_RATE, AudioBlock, TrackSource, now_us};

use crate::webaudio::bus::Bus;

pub struct TrackOut {
    source: Arc<TrackSource>,
    channels: usize,
    /// Interleaved samples of the next block.
    block: Vec<f32>,
    /// The last input frame, and the position of the next output frame behind
    /// it (in input frames).
    last: [f32; 2],
    at: f64,
}

impl TrackOut {
    pub fn new(source: Arc<TrackSource>) -> TrackOut {
        TrackOut {
            source,
            channels: 0,
            block: Vec::new(),
            last: [0.0; 2],
            at: 1.0,
        }
    }

    pub fn source(&self) -> &Arc<TrackSource> {
        &self.source
    }

    /// The page can still hear it.
    pub fn in_use(&self) -> bool {
        self.source.in_use()
    }

    /// Take one quantum rendered at `rate`.
    pub fn push_bus(&mut self, input: &Bus, rate: f64) {
        let blocks = input.blocks();
        let frames = blocks.first().map_or(0, |b| b.len());
        self.push(input.channels(), frames, rate, |c, i| {
            blocks.get(c).map_or(0.0, |b| b[i])
        });
    }

    /// Take `frames` frames at `rate`: `sample(channel, frame)`. Of more than
    /// two channels only the front ones are used.
    pub fn push(
        &mut self,
        channels: usize,
        frames: usize,
        rate: f64,
        sample: impl Fn(usize, usize) -> f32,
    ) {
        if frames == 0 || !self.source.wanted() {
            self.block.clear();
            return;
        }
        // Tracks have one or two channels.
        let channels = channels.clamp(1, 2);
        if self.channels != channels {
            self.channels = channels;
            self.block.clear();
        }
        if self.block.is_empty() {
            self.block.reserve(AUDIO_BLOCK * 2);
        }
        if rate == f64::from(AUDIO_RATE) {
            for i in 0..frames {
                for c in 0..channels {
                    self.block.push(sample(c, i));
                }
                self.finish(channels);
            }
            return;
        }
        let step = rate / f64::from(AUDIO_RATE);
        // Input frame 0 is `last`, 1 the quantum's first one.
        while self.at < frames as f64 {
            let (i, t) = (self.at as usize, self.at.fract() as f32);
            for c in 0..channels {
                let a = if i == 0 {
                    self.last[c]
                } else {
                    sample(c, i - 1)
                };
                self.block.push(a + (sample(c, i) - a) * t);
            }
            self.finish(channels);
            self.at += step;
        }
        self.at -= frames as f64;
        for c in 0..channels {
            self.last[c] = sample(c, frames - 1);
        }
    }

    fn finish(&mut self, channels: usize) {
        if self.block.len() < AUDIO_BLOCK * channels {
            return;
        }
        let samples = std::mem::replace(&mut self.block, Vec::with_capacity(AUDIO_BLOCK * 2));
        let length = AUDIO_BLOCK as i64 * 1_000_000 / i64::from(AUDIO_RATE);
        self.source.push_audio(Arc::new(AudioBlock {
            channels: channels as u16,
            timestamp_us: now_us() - length,
            samples,
        }));
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::media::{AudioCommand, AudioNodeKind};
    use lumen_common::tracks::{Sample, Track, TrackKind};

    use super::*;
    use crate::webaudio::graph::Graph;

    /// A 1 kHz tone through a destination node of a context at `rate`.
    fn record(rate: f64) -> Vec<Arc<AudioBlock>> {
        let mut graph = Graph::new(rate);
        let source = TrackSource::new(TrackKind::Audio, || {});
        let track = Track::new(&source);
        let reader = track.reader(1000, None);
        for (node, kind) in [
            (1, AudioNodeKind::Oscillator),
            (2, AudioNodeKind::MediaStreamDestination),
        ] {
            graph.apply(AudioCommand::CreateNode {
                node,
                kind,
                count: 1,
                ring: None,
            });
        }
        graph.apply(AudioCommand::SetTrackSource { node: 2, source });
        graph.apply(AudioCommand::InitParam {
            node: 1,
            param: 0,
            value: 1000.0,
        });
        graph.apply(AudioCommand::Connect {
            src: 1,
            dst: 2,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
        graph.apply(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: None,
        });
        // The page dropped both nodes; the track keeps them.
        graph.apply(AudioCommand::ReleaseNode { node: 1 });
        graph.apply(AudioCommand::ReleaseNode { node: 2 });
        for _ in 0..(rate / 128.0) as usize {
            graph.render_quantum();
        }
        graph.apply(AudioCommand::Stop { node: 1, when: 0.0 });
        for _ in 0..100 {
            graph.render_quantum();
        }
        let mut out = Vec::new();
        while let Some(Sample::Audio(block)) = reader.try_next() {
            out.push(block);
        }
        let last = out.last().expect("sound");
        assert!(last.samples.iter().all(|s| *s == 0.0), "silence goes on");
        // Nobody can hear it any more: the graph lets go.
        track.stop();
        for _ in 0..200 {
            graph.render_quantum();
        }
        graph.reap();
        assert!(graph.take_reports().any(|r| r.node == 2 && r.free));
        out
    }

    #[test]
    fn a_tone_arrives_at_48_khz_from_any_rate() {
        for rate in [48_000.0, 44_100.0, 96_000.0, 8_000.0] {
            let blocks = record(rate);
            let one_second = blocks.iter().take(95);
            let mut mono: Vec<f32> = Vec::new();
            for b in one_second {
                assert_eq!((b.frames(), b.channels), (AUDIO_BLOCK, 2));
                mono.extend(b.samples.iter().step_by(2));
            }
            let ups = mono
                .windows(2)
                .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
                .count();
            assert!(
                (945..=951).contains(&ups),
                "{rate}: {ups} periods in 0.95 s"
            );
            let peak = mono.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.9..=1.01).contains(&peak), "{rate}: {peak}");
        }
    }
}
