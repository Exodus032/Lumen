//! Private memory, processor time and dropped frames of one playing video: `video_cost FILE
//! [seconds] [loop|hidden]`, read like the shell reads it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::media::MediaPlayer;
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_media::player::Player;

struct File(Vec<u8>);

impl Fetcher for File {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let range = request.headers.iter().find(|(n, _)| n == "Range");
        let (a, b) = range.unwrap().1[6..].split_once('-').unwrap();
        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
        let total = self.0.len();
        let (a, b) = (a.min(total), (b + 1).min(total));
        Ok(Response {
            url: request.url.clone(),
            status: 206,
            headers: vec![("content-range".into(), format!("bytes {a}-{b}/{total}"))],
            body: self.0[a..b].to_vec(),
            tainting: Tainting::Basic,
        })
    }
}

/// Megabytes, and seconds of processor time so far.
fn cost() -> (f64, f64) {
    let script = format!(
        "$p = Get-Process -Id {}; $p.PrivateMemorySize64; $p.TotalProcessorTime.Ticks",
        std::process::id()
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let mut numbers = text.split_whitespace().map(|n| n.parse::<f64>().unwrap());
    let mut next = || numbers.next().unwrap();
    (next() / 1_048_576.0, next() / 1e7)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = File(std::fs::read(&args[0]).unwrap());
    let seconds: f64 = args.get(1).map_or(8.0, |s| s.parse().unwrap());
    let has = |name: &str| args.iter().any(|a| a == name);
    lumen_media::MediaEngine::new().media_foundation_available();
    let (before, spent) = cost();
    let url = Url::parse("https://a.test/v").unwrap();
    let request = Request::from_browser(url, Destination::Other);
    let mut player = Player::open(request, Arc::new(file), true, None);
    player.set_volume(0.0, true);
    player.play();
    let start = Instant::now();
    let mut most = 0.0f64;
    let mut next = 2.0;
    while start.elapsed().as_secs_f64() < seconds {
        if !has("hidden") || start.elapsed().as_secs_f64() < 2.0 {
            let _ = player.surface().current_frame();
        }
        if start.elapsed().as_secs_f64() > next {
            next += 1.0;
            most = most.max(cost().0 - before);
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let (now, time) = cost();
    let percent = (time - spent) / start.elapsed().as_secs_f64() * 100.0;
    println!(
        "{:.1} MB now, {most:.1} MB at most, {percent:.0}% of a core, {:?}",
        now - before,
        player.state()
    );
    drop(player);
    std::thread::sleep(Duration::from_millis(500));
    println!("{:.1} MB after", cost().0 - before);
}
