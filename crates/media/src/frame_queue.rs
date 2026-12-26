//! Decoded frames between the decoder and the screen.

use std::collections::VecDeque;

use crate::convert::{Nv12Frame, Options};

/// Decoded frames waiting for their time: as many as last this long, two to
/// three (3.1 MB each at 1080p).
const DECODED_SECONDS: f64 = 0.05;
const MAX_DECODED: usize = 3;
/// The same before a change of decoders, which takes a tenth of a second (a
/// process and a driver may have to start).
const BRIDGED_SECONDS: f64 = 0.25;
const MAX_BRIDGED: usize = 12;
/// A decoded frame.
#[derive(Debug)]
pub struct Decoded {
    pub frame: Nv12Frame,
    /// How to convert it: of its own quality.
    pub opts: Options,
}

/// Decoded frames by presentation time.
#[derive(Default)]
pub struct FrameQueue {
    frames: VecDeque<Decoded>,
    /// Another decoder follows soon.
    pub bridges: bool,
    /// It is there, and has to start while the frames of the old one last.
    pub starts: bool,
}

impl FrameQueue {
    pub fn full(&self) -> bool {
        let (Some(first), Some(last)) = (self.frames.front(), self.frames.back()) else {
            return false;
        };
        if self.starts {
            return false;
        }
        let count = self.frames.len();
        // From one picture to the last one's end.
        let between = (last.frame.pts - first.frame.pts) / (count - 1).max(1) as f64;
        let (most, seconds) = if self.bridges {
            (MAX_BRIDGED, BRIDGED_SECONDS)
        } else {
            (MAX_DECODED, DECODED_SECONDS)
        };
        count >= most || (count >= 2 && between * count as f64 >= seconds)
    }

    pub fn push(&mut self, frame: Nv12Frame, opts: Options) {
        self.starts = false;
        // (In order already, but for streams that do not state how far they
        // reorder.)
        let at = self.frames.iter().rposition(|f| f.frame.pts <= frame.pts);
        self.frames
            .insert(at.map_or(0, |at| at + 1), Decoded { frame, opts });
    }

    /// Memory of the waiting frames.
    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.frames.iter().map(|f| f.frame.data.len()).sum()
    }

    pub fn front(&self) -> Option<&Decoded> {
        self.frames.front()
    }

    pub fn pop(&mut self) -> Option<Decoded> {
        self.frames.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

#[cfg(test)]
mod changes {
    use super::*;

    #[test]
    fn a_new_decoder_starts_while_the_old_frames_last() {
        let mut queue = FrameQueue {
            bridges: true,
            ..FrameQueue::default()
        };
        let push = |queue: &mut FrameQueue, i: u32| {
            let frame = Nv12Frame {
                pts: f64::from(i) / 60.0,
                ..Nv12Frame::default()
            };
            queue.push(frame, Options::default());
        };
        let mut held = 0;
        while !queue.full() {
            push(&mut queue, held);
            held += 1;
        }
        assert_eq!(held, 12);
        queue.bridges = false;
        assert!(queue.full());
        queue.starts = true;
        assert!(!queue.full());
        push(&mut queue, held);
        assert!(queue.full());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Coded height, NV12.
    const FRAME: usize = 1920 * 1088 * 3 / 2;

    fn frame(pts: f64) -> Nv12Frame {
        Nv12Frame {
            data: vec![0; FRAME].into(),
            pts,
            ..Nv12Frame::default()
        }
    }

    #[test]
    fn a_1080p_stream_waits_in_few_megabytes() {
        for (rate, most) in [(24.0, 2), (30.0, 2), (60.0, 3), (120.0, 3)] {
            let mut queue = FrameQueue::default();
            let mut held = 0;
            for i in 0..100 {
                while queue.full() {
                    queue.pop();
                }
                queue.push(frame(f64::from(i) / rate), Options::default());
                held = held.max(queue.bytes());
            }
            assert_eq!(held, most * FRAME, "{rate} frames per second");
        }
    }

    #[test]
    fn frames_come_out_by_time() {
        let mut queue = FrameQueue::default();
        for pts in [0.1, 0.0, 0.05] {
            queue.push(frame(pts), Options::default());
        }
        let order: Vec<f64> = std::iter::from_fn(|| queue.pop())
            .map(|f| f.frame.pts)
            .collect();
        assert_eq!(order, [0.0, 0.05, 0.1]);
    }
}
