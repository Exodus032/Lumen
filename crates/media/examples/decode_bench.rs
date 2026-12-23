use std::time::Instant;
use lumen_media::decode::H264Decoder;
use lumen_media::mp4::{Codec, Movie};
fn private_mb() -> f64 {
    let script = format!("(Get-Process -Id {}).PrivateMemorySize64", std::process::id());
    let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse::<f64>().unwrap() / 1_048_576.0
}
fn main() {
    let data = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    lumen_media::MediaEngine::new().media_foundation_available();
    let movie = Movie::parse(&data).unwrap();
    let track = movie.video_track().unwrap();
    let Some(Codec::Avc { sps, pps, nal_len }) = track.codec.clone() else { panic!() };
    let base = private_mb();
    let mut d = H264Decoder::new(&sps, &pps, nal_len).unwrap();
    let (mut out, mut last, mut wrong, mut first, mut held) = (0usize, -1.0, 0, 0usize, 0usize);
    let mut times = Vec::new();
    let start = Instant::now();
    let mut mb = 0.0;
    let mut skip = 0.0;
    for (i, s) in track.samples.iter().enumerate() {
        let t = Instant::now();
        let (_, pts) = track.sample_time(s);
        d.push(&data[s.offset as usize..][..s.size as usize], pts, 0.0, s.keyframe).unwrap();
        while let Some(f) = d.pull().unwrap() { out += 1; if f.pts < last { wrong += 1; } last = f.pts; if out == 1 { first = i; } }
        held = held.max(i + 1 - out);
        times.push(t.elapsed().as_secs_f64() * 1e3);
        if i == 100 { let t = Instant::now(); mb = private_mb() - base; skip = t.elapsed().as_secs_f64(); }
    }
    d.signal_eos().unwrap();
    while let Some(f) = d.pull().unwrap() { out += 1; if f.pts < last { wrong += 1; } last = f.pts; }
    times.sort_by(f64::total_cmp);
    let n = times.len();
    println!("{out}/{n} frames, {wrong} out of order, first after {first}, holds {held}, {mb:.1} MB, ms p10 {:.1} p50 {:.1} p95 {:.1}, {:.0} fps", times[n / 10], times[n / 2], times[n * 95 / 100], n as f64 / (start.elapsed().as_secs_f64() - skip));
}
