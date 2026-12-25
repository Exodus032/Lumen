//! Audio buses: one quantum of `n` channels, and the Web Audio up- and
//! down-mixing rules between channel layouts.

use lumen_common::media::{ChannelInterpretation, RENDER_QUANTUM};

/// Frames per render quantum (Web Audio's fixed block size).
pub const QUANTUM: usize = RENDER_QUANTUM;
/// One quantum of one channel.
pub type Block = [f32; QUANTUM];
/// Most channels a node, buffer or connection can have.
pub const MAX_CHANNELS: usize = 32;

/// One quantum of audio. Channel storage only grows, so a bus stops
/// allocating once it has seen its largest channel count.
pub struct Bus {
    blocks: Vec<Block>,
    channels: usize,
    /// Every sample is zero (lets nodes skip work).
    silent: bool,
}

impl Bus {
    pub fn new(channels: usize) -> Bus {
        Bus {
            blocks: vec![[0.0; QUANTUM]; channels],
            channels,
            silent: true,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Change the channel count; a changed bus is silent.
    pub fn set_channels(&mut self, channels: usize) {
        if channels == self.channels {
            return;
        }
        self.clear();
        if channels > self.blocks.len() {
            self.blocks.resize(channels, [0.0; QUANTUM]);
        }
        self.channels = channels;
    }

    pub fn is_silent(&self) -> bool {
        self.silent
    }

    pub fn clear(&mut self) {
        if !self.silent {
            self.blocks[..self.channels].fill([0.0; QUANTUM]);
            self.silent = true;
        }
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks[..self.channels]
    }

    /// The channels for writing; the bus counts as audible from here on.
    pub fn write(&mut self) -> &mut [Block] {
        self.silent = false;
        &mut self.blocks[..self.channels]
    }

    /// Take the channel count and samples of `other`.
    pub fn copy_from(&mut self, other: &Bus) {
        self.set_channels(other.channels);
        if other.silent {
            self.clear();
        } else {
            self.write().copy_from_slice(other.blocks());
        }
    }

    /// Add `other`, mixed to this bus's channel count.
    pub fn mix_from(&mut self, other: &Bus, interpretation: ChannelInterpretation) {
        if other.silent {
            return;
        }
        if self.silent && self.channels == other.channels {
            self.write().copy_from_slice(other.blocks());
        } else {
            mix(other.blocks(), self.write(), interpretation);
        }
    }
}

/// One term of a mix: `(source channel, destination channel, gain)`.
type Route = (usize, usize, f32);

/// The `speakers` matrix between two different layouts; `None` mixes
/// discretely.
fn speaker_routes(src: usize, dst: usize) -> Option<&'static [Route]> {
    /// √½.
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    Some(match (src, dst) {
        // Up-mixing.
        (1, 2 | 4) => &[(0, 0, 1.0), (0, 1, 1.0)],
        (1, 6) => &[(0, 2, 1.0)],
        (2, 4 | 6) => &[(0, 0, 1.0), (1, 1, 1.0)],
        (4, 6) => &[(0, 0, 1.0), (1, 1, 1.0), (2, 4, 1.0), (3, 5, 1.0)],
        // Down-mixing.
        (2, 1) => &[(0, 0, 0.5), (1, 0, 0.5)],
        (4, 1) => &[(0, 0, 0.25), (1, 0, 0.25), (2, 0, 0.25), (3, 0, 0.25)],
        (6, 1) => &[(0, 0, H), (1, 0, H), (2, 0, 1.0), (4, 0, 0.5), (5, 0, 0.5)],
        (4, 2) => &[(0, 0, 0.5), (2, 0, 0.5), (1, 1, 0.5), (3, 1, 0.5)],
        (6, 2) => &[
            (0, 0, 1.0),
            (2, 0, H),
            (4, 0, H),
            (1, 1, 1.0),
            (2, 1, H),
            (5, 1, H),
        ],
        (6, 4) => &[
            (0, 0, 1.0),
            (2, 0, H),
            (1, 1, 1.0),
            (2, 1, H),
            (4, 2, 1.0),
            (5, 3, 1.0),
        ],
        _ => return None,
    })
}

/// Add the `src` channels to `dst` by the Web Audio mixing rules. The
/// layouts `speakers` knows are mono, stereo, quad (L R SL SR) and 5.1
/// (L R C LFE SL SR); every other pair mixes discretely.
pub fn mix<S: AsRef<[f32]>, D: AsMut<[f32]>>(
    src: &[S],
    dst: &mut [D],
    interpretation: ChannelInterpretation,
) {
    if src.len() != dst.len()
        && interpretation == ChannelInterpretation::Speakers
        && let Some(routes) = speaker_routes(src.len(), dst.len())
    {
        for &(from, to, gain) in routes {
            for (d, s) in dst[to].as_mut().iter_mut().zip(src[from].as_ref()) {
                *d += *s * gain;
            }
        }
        return;
    }
    for (d, s) in dst.iter_mut().zip(src) {
        for (d, s) in d.as_mut().iter_mut().zip(s.as_ref()) {
            *d += *s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChannelInterpretation::{Discrete, Speakers};

    /// Channel `c` of the input is the constant `10^c`, so every output
    /// sample shows which channels it was mixed from.
    fn mixed(src: usize, dst: usize, interpretation: ChannelInterpretation) -> Vec<f32> {
        let mut input = Bus::new(src);
        for (c, block) in input.write().iter_mut().enumerate() {
            block.fill(10f32.powi(c as i32));
        }
        let mut output = Bus::new(dst);
        output.mix_from(&input, interpretation);
        output.blocks().iter().map(|b| b[QUANTUM - 1]).collect()
    }

    #[track_caller]
    fn assert_mix(src: usize, dst: usize, want: &[f32]) {
        let got = mixed(src, dst, Speakers);
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want) {
            assert!(
                (g - w).abs() <= w.abs() * 1e-5,
                "{src}>{dst}: {got:?} vs {want:?}"
            );
        }
    }

    #[test]
    fn speakers_up_mix() {
        assert_mix(1, 2, &[1.0, 1.0]);
        assert_mix(1, 4, &[1.0, 1.0, 0.0, 0.0]);
        assert_mix(1, 6, &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert_mix(2, 4, &[1.0, 10.0, 0.0, 0.0]);
        assert_mix(2, 6, &[1.0, 10.0, 0.0, 0.0, 0.0, 0.0]);
        assert_mix(4, 6, &[1.0, 10.0, 0.0, 0.0, 100.0, 1000.0]);
    }

    #[test]
    fn speakers_down_mix() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert_mix(2, 1, &[5.5]);
        assert_mix(4, 1, &[277.75]);
        assert_mix(6, 1, &[h * 11.0 + 100.0 + 0.5 * 110_000.0]);
        assert_mix(4, 2, &[50.5, 505.0]);
        assert_mix(6, 2, &[1.0 + h * 10_100.0, 10.0 + h * 100_100.0]);
        assert_mix(6, 4, &[1.0 + h * 100.0, 10.0 + h * 100.0, 1e4, 1e5]);
    }

    /// Layouts without a speaker matrix and `discrete` fill or drop channels.
    #[test]
    fn other_layouts_mix_discretely() {
        assert_mix(3, 2, &[1.0, 10.0]);
        assert_mix(1, 3, &[1.0, 0.0, 0.0]);
        assert_mix(8, 6, &[1.0, 10.0, 1e2, 1e3, 1e4, 1e5]);
        assert_eq!(mixed(1, 2, Discrete), [1.0, 0.0]);
        assert_eq!(mixed(2, 1, Discrete), [1.0]);
        assert_eq!(mixed(6, 2, Discrete), [1.0, 10.0]);
    }

    #[test]
    fn a_smaller_then_larger_bus_has_no_stale_samples() {
        let mut bus = Bus::new(2);
        bus.write()[1].fill(3.0);
        bus.set_channels(1);
        bus.write()[0].fill(1.0);
        bus.set_channels(2);
        assert!(bus.is_silent());
        assert!(bus.blocks().iter().flatten().all(|&s| s == 0.0));
    }
}
