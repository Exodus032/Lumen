//! What one playing 1080p video costs once it runs: processor time of this
//! process, private memory, frames shown and dropped.
//!
//! `video_cost FILE SECONDS full|small|hidden|paused [MIME] [COUNT]`: read like
//! the shell reads it; with a type, FILE (fragmented) goes through a
//! `SourceBuffer`. (A core has as many cycles per second as its nominal clock.)

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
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

/// Reads the counters of this process. (Processor time comes from samples at
/// each clock tick, which short pieces of work slip through: cycles do not.)
struct Meter(std::process::Child, BufReader<std::process::ChildStdout>);

impl Meter {
    fn new() -> Meter {
        let script = format!(
            "Add-Type -Name K -Namespace W -MemberDefinition '[DllImport(\"kernel32\")] \
             public static extern bool QueryProcessCycleTime(IntPtr h, out ulong c);'; \
             $p = Get-Process -Id {}; $h = $p.Handle; $c = [uint64]0; \
             while ([Console]::ReadLine() -ne $null) {{ $p.Refresh(); \
             [void][W.K]::QueryProcessCycleTime($h, [ref]$c); \
             $g = @($p.Modules.ModuleName -match '^(nvwgf2um|atidxx|amdxx|igd10um|igd11)').Count; \
             \"$($p.PrivateMemorySize64) $c $g\" }}",
            std::process::id()
        );
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Meter(child, out)
    }

    /// Megabytes, cycles so far, and whether a graphics driver is loaded.
    fn read(&mut self) -> (f64, f64, bool) {
        writeln!(self.0.stdin.as_mut().unwrap()).unwrap();
        let mut line = String::new();
        self.1.read_line(&mut line).unwrap();
        let mut numbers = line.split_whitespace().map(|n| n.parse::<f64>().unwrap());
        let mut next = || numbers.next().unwrap();
        (next() / 1_048_576.0, next(), next() > 0.0)
    }
}

/// A playing video.
fn open(bytes: Vec<u8>, mode: &str, mime: Option<&String>) -> Player {
    let mut player = if let Some(mime) = mime {
        let mut player = Player::open_media_source(true, None);
        let sb = player.add_source_buffer(mime).expect("a supported type");
        for part in bytes.chunks(1 << 18) {
            player.append(sb, part).expect("append");
        }
        player.end_of_stream();
        player
    } else {
        let url = Url::parse("https://a.test/v").unwrap();
        let request = Request::from_browser(url, Destination::Other);
        Player::open(request, Arc::new(File(bytes)), true, None)
    };
    player.set_volume(0.0, true);
    if mode == "small" {
        player.surface().shown_at(480, 270);
    } else {
        player.surface().shown_at(1920, 1080);
    }
    player.play();
    player
}

fn main() {
    lumen_media::accel::enable(true);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bytes = std::fs::read(&args[0]).unwrap();
    let seconds: f64 = args[1].parse().unwrap();
    let mode = args[2].as_str();
    let count: usize = args.get(4).map_or(1, |n| n.parse().unwrap());
    lumen_media::MediaEngine::new().media_foundation_available();
    let mut meter = Meter::new();
    let before = meter.read().0;
    let mut players: Vec<Player> = (0..count)
        .map(|_| open(bytes.clone(), mode, args.get(3).filter(|m| !m.is_empty())))
        .collect();
    let play = |players: &[Player], seconds: f64| {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < seconds {
            for player in players {
                if matches!(mode, "full" | "small") {
                    let _ = player.surface().current_frame();
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        start.elapsed().as_secs_f64()
    };
    play(&players, 3.0);
    if mode == "paused" {
        players.iter_mut().for_each(|player| player.pause());
        play(&players, 1.0);
    }
    let sum = |players: &[Player]| {
        let states = players.iter().map(|player| player.state());
        states.fold((0, 0, 0), |sum, s| {
            (
                sum.0 + s.frames_decoded,
                sum.1 + s.frames_presented,
                sum.2 + s.frames_dropped,
            )
        })
    };
    let (first, state) = (meter.read(), sum(&players));
    let wall = play(&players, seconds);
    let (last, now) = (meter.read(), sum(&players));
    println!(
        "{:.0} Mcycles/s, {:.0} MB, {:.1} decoded/s, {:.1} shown/s, {} dropped{}",
        (last.1 - first.1) / wall / 1e6,
        last.0 - before,
        f64::from(now.0 - state.0) / wall,
        f64::from(now.1 - state.1) / wall,
        now.2,
        if last.2 { ", graphics driver" } else { "" }
    );
}
