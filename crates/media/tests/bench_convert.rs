#![cfg(windows)]
use lumen_media::convert::{Crop, Nv12Frame, Options, convert};
use std::time::Instant;

#[test]
fn bench_1080p() {
    let w = 1920u32;
    let h = 1088u32;
    let stride = w as usize;
    let mut data = vec![100u8; stride * h as usize];
    data.extend(vec![120u8; stride * (h as usize / 2)]);
    let frame = Nv12Frame {
        width: w,
        height: h,
        stride,
        crop: Crop {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        data: data.into(),
        pts: 0.0,
        dur: 0.0,
    };
    let mut out = Vec::new();
    let mut times = Vec::new();
    for _ in 0..40 {
        let t = Instant::now();
        convert(&frame, Options::default(), &mut out);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    eprintln!(
        "convert ms: min {:.2} median {:.2} p90 {:.2} max {:.2}",
        times[0], times[20], times[36], times[39]
    );
}
