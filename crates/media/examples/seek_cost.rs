//! What the decoders need from a key frame to a picture far behind it, and
//! what a seek takes: `seek_cost FILE raw|seek [SECONDS]`. FILE is fragmented.

use std::time::Instant;

use lumen_media::decode::VideoDecoder;
use lumen_media::mp4::{Kind, SegmentParser};

fn cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryProcessCycleTime(h: isize, c: *mut u64) -> i32;
    }
    let mut c = 0;
    unsafe { QueryProcessCycleTime(-1, &mut c) };
    c
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bytes = std::fs::read(&args[0]).unwrap();
    lumen_media::MediaEngine::new().media_foundation_available();
    let mut parser = SegmentParser::new();
    let parsed = parser.append(&bytes).unwrap();
    let init = parser.init().unwrap();
    let track = init.tracks.iter().find(|t| t.kind == Kind::Video).unwrap();
    let codec = track.codec.clone().unwrap();
    let samples: Vec<_> = parsed
        .samples
        .iter()
        .filter(|s| s.track_id == track.id)
        .collect();
    let second = samples.iter().skip(1).position(|s| s.keyframe).unwrap() + 1;
    for skip in [false, true] {
        for round in 0..3 {
            let t = Instant::now();
            let c0 = cycles();
            let mut decoder = if args.iter().any(|a| a == "card") {
                lumen_media::accel::enable(true);
                let wish = lumen_media::accel::Wish {
                    size: codec.size().unwrap(),
                    shown: None,
                    late: true,
                    rate: 60,
                    lasting: true,
                    brief: false,
                    heavy: true,
                };
                VideoDecoder::on_card(&codec, lumen_media::accel::claim(wish).unwrap()).unwrap()
            } else {
                VideoDecoder::new(&codec).unwrap()
            };
            let opened = t.elapsed();
            let (mut fed, mut out) = (0, 0);
            let mut first = None;
            for s in &samples[..second] {
                if skip
                    && !s.keyframe
                    && args[1] == "avc"
                    && s.data[4] >> 5 & 3 == 0
                    && matches!(s.data[4] & 31, 1)
                    || skip
                        && args[1] == "hevc"
                        && !s.keyframe
                        && matches!(s.data[4] >> 1 & 63, 0 | 2 | 4 | 6 | 8 | 10 | 12 | 14)
                {
                    continue;
                }
                while !decoder.takes_more() {
                    if let Some(f) = decoder.pull().unwrap() {
                        out += 1;
                        decoder.recycle(f);
                    }
                }
                decoder.push(&s.data, s.pts, s.dur, s.keyframe).unwrap();
                fed += 1;
                while let Some(f) = decoder.pull().unwrap() {
                    first.get_or_insert(t.elapsed());
                    out += 1;
                    decoder.recycle(f);
                }
            }
            decoder.signal_eos().unwrap();
            while let Some(f) = decoder.pull().unwrap() {
                out += 1;
                decoder.recycle(f);
            }
            println!(
                "skip {skip} round {round}: {fed} of {second} fed, {out} out, open {opened:?}, first {first:?}, all {:?}, {:.2} ms each, {} Mcycles",
                t.elapsed(),
                t.elapsed().as_secs_f64() * 1e3 / fed as f64,
                (cycles() - c0) / 1_000_000
            );
        }
    }
}
