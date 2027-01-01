//! What a decoder needs from a keyframe to the next one, as on the way to a
//! position far behind it: `seek_cost FILE` (a fragmented film) for an ordinary
//! decoder and a hasty one, with all pictures and without the needless ones.

use std::time::Instant;

use lumen_media::decode::VideoDecoder;
use lumen_media::mp4::{Kind, SegmentParser, is_disposable};

fn main() {
    let file = std::env::args().nth(1).expect("a file");
    let bytes = std::fs::read(file).unwrap();
    lumen_media::MediaEngine::new().media_foundation_available();
    let mut parser = SegmentParser::new();
    let parsed = parser.append(&bytes).unwrap();
    let mut tracks = parser.init().unwrap().tracks.iter();
    let track = tracks.find(|t| t.kind == Kind::Video).unwrap();
    let codec = track.codec.clone().unwrap();
    let samples = parsed.samples.iter().filter(|s| s.track_id == track.id);
    let samples: Vec<_> = samples.collect();
    let group = samples.iter().skip(1).position(|s| s.keyframe).unwrap() + 1;
    for (hasty, all) in [(false, true), (true, true), (false, false), (true, false)] {
        for _ in 0..3 {
            let start = Instant::now();
            let make = match hasty {
                true => VideoDecoder::hasty,
                false => VideoDecoder::new,
            };
            let mut decoder = make(&codec).unwrap();
            let (mut fed, mut out) = (0, 0);
            let mut pull = |decoder: &mut VideoDecoder| {
                while let Some(frame) = decoder.pull().unwrap() {
                    out += 1;
                    decoder.recycle(frame);
                }
            };
            for s in &samples[..group] {
                if all || !is_disposable(&codec, &s.data) {
                    while !decoder.takes_more() {
                        pull(&mut decoder);
                    }
                    decoder.push(&s.data, s.pts, s.dur, s.keyframe).unwrap();
                    fed += 1;
                    pull(&mut decoder);
                }
            }
            decoder.signal_eos().unwrap();
            pull(&mut decoder);
            println!(
                "{}, {fed} of {group} pictures: {:?}",
                if hasty { "hasty" } else { "ordinary" },
                start.elapsed()
            );
            assert_eq!(out, fed);
        }
    }
}
