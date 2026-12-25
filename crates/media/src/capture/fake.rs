//! Fake capture devices for tests and automation, like Chrome's
//! `--use-fake-device-for-media-stream` (same names, picture sizes and
//! rate): a camera showing a test pattern and microphones that beep. Screens
//! and windows to share are pages of made-up lines ([`displays`]). They
//! touch no hardware and see nothing of the user's.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display_capture::Surface;
use lumen_common::permissions::{
    CameraFormat, CaptureRequest, CaptureResult, MediaDevice, MediaKind,
};
use lumen_common::tracks::{
    AUDIO_BLOCK, AUDIO_RATE, AudioBlock, FramePool, PixelFormat, TrackKind, TrackSource,
    VideoFrame, now_us,
};

use super::display::{Grabbed, Picture, Target, bounded};

const CAMERA: &str = "/dev/video0";
const SIZES: [(u32, u32); 7] = [
    (96, 96),
    (160, 120),
    (320, 240),
    (640, 480),
    (1280, 720),
    (1920, 1080),
    (3840, 2160),
];
const RATE: f64 = 20.0;
/// The beep: a tone every half second.
const TONE_HZ: f32 = 440.0;
const TONE_LEVEL: f32 = 0.5;
const PERIOD: usize = AUDIO_RATE as usize / 2;
const TONE_LEN: usize = AUDIO_RATE as usize / 10;

pub fn devices() -> Vec<MediaDevice> {
    let device = |kind, id: &str, label: &str| MediaDevice {
        kind,
        id: id.to_owned(),
        label: label.to_owned(),
        group: format!("fake {kind:?} {id}"),
    };
    let sound = |kind, what: &str| {
        [
            device(kind, "default", &format!("Fake Default Audio {what}")),
            device(kind, "1", &format!("Fake Audio {what} 1")),
            device(kind, "2", &format!("Fake Audio {what} 2")),
        ]
    };
    let mut out = sound(MediaKind::AudioInput, "Input").to_vec();
    out.push(device(MediaKind::VideoInput, CAMERA, "fake_device_0"));
    out.extend(sound(MediaKind::AudioOutput, "Output"));
    out
}

pub fn camera_formats(id: &str) -> Vec<CameraFormat> {
    if id != CAMERA {
        return Vec::new();
    }
    SIZES
        .iter()
        .map(|&(width, height)| CameraFormat {
            width,
            height,
            rate: RATE,
        })
        .collect()
}

/// Tells the producing thread to leave, at once.
#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    changed: Condvar,
}

impl Stop {
    fn set(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    /// Sleep until `due`; true: stop.
    fn wait_until(&self, due: Instant) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        let left = due.saturating_duration_since(Instant::now());
        *self
            .changed
            .wait_timeout_while(guard, left, |stopped| !*stopped)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }
}

pub fn open(request: CaptureRequest) -> CaptureResult {
    let stop = Arc::new(Stop::default());
    let end = Arc::clone(&stop);
    match request {
        CaptureRequest::Camera { id, format } => {
            if !camera_formats(&id).contains(&format) {
                return Err("no such fake camera format".to_owned());
            }
            let source = TrackSource::new(TrackKind::Video, move || end.set());
            source.set_video_size(format.width, format.height);
            let out = Arc::clone(&source);
            spawn("lumen-fake-camera", move || camera(&out, format, &stop))?;
            Ok(source)
        }
        CaptureRequest::Microphone { id, channels, .. } => {
            let known = |d: &MediaDevice| d.kind == MediaKind::AudioInput && d.id == id;
            if !devices().iter().any(known) {
                return Err("no such fake microphone".to_owned());
            }
            let source = TrackSource::new(TrackKind::Audio, move || end.set());
            let out = Arc::clone(&source);
            let channels = channels.clamp(1, 2);
            spawn("lumen-fake-mic", move || microphone(&out, channels, &stop))?;
            Ok(source)
        }
    }
}

// --- displays -----------------------------------------------------------------

/// A made-up screen or window: title, size, whether its lines scroll, and
/// when it closes.
type Display = (Surface, &'static str, (u32, u32), bool, Option<Duration>);
const DISPLAYS: [Display; 4] = [
    (Surface::Monitor, "Fake Screen 1", (1920, 1080), true, None),
    (Surface::Monitor, "Fake Screen 2", (1920, 1080), false, None),
    (Surface::Window, "Fake Window", (801, 600), false, None),
    (
        Surface::Window,
        "Fake Closing Window",
        (640, 360),
        true,
        Some(Duration::from_millis(1500)),
    ),
];
/// Lines a scrolling display moves by per picture.
const SCROLL: usize = 8;

pub fn displays() -> Vec<Target> {
    let all = DISPLAYS.iter().enumerate();
    all.map(|(i, d)| Target {
        surface: d.0,
        id: i as isize,
        title: d.1.to_owned(),
    })
    .collect()
}

pub fn display(id: isize) -> Result<Box<dyn Picture>, String> {
    let known = usize::try_from(id).ok().and_then(|i| DISPLAYS.get(i));
    let &(_, _, size, moving, life) = known.ok_or("no such fake display")?;
    Ok(Box::new(Lines {
        size,
        moving,
        closes: life.map(|l| Instant::now() + l),
        page: Vec::new(),
        painted: (0, 0),
        n: 0,
        pool: FramePool::default(),
    }))
}

/// Dark words on white with a colored square in each corner (green, red,
/// blue, yellow).
struct Lines {
    size: (u32, u32),
    moving: bool,
    closes: Option<Instant>,
    /// Two pictures' height of brightness, `painted` wide.
    page: Vec<u8>,
    painted: (u32, u32),
    n: usize,
    pool: FramePool,
}

impl Lines {
    fn write(&mut self, (w, h): (u32, u32)) {
        let (w, h) = (w as usize, h as usize);
        self.page.clear();
        self.page.resize(w * h * 2, 235);
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as usize
        };
        for line in self.page.chunks_exact_mut(w * 16) {
            let mut x = 8;
            while x + 40 < w {
                let word = 8 + random() % 32;
                for (y, row) in line.chunks_exact_mut(w).enumerate().skip(4).take(8) {
                    for (i, p) in row[x..x + word].iter_mut().enumerate() {
                        if (i + y * 3) % 5 < 2 {
                            *p = 40;
                        }
                    }
                }
                x += word + 8;
            }
        }
    }
}

impl Picture for Lines {
    fn size(&self) -> Option<(u32, u32)> {
        Some(self.size)
    }

    fn moves(&self) -> bool {
        self.moving
    }

    fn grab(&mut self, bound: Option<(u32, u32)>, _: bool) -> Grabbed {
        if self.closes.is_some_and(|at| at <= Instant::now()) {
            return Grabbed::Gone;
        }
        let size = bounded(self.size.0, self.size.1, bound);
        let (width, height) = (size.0 & !1, size.1 & !1);
        if self.painted != (width, height) {
            self.painted = (width, height);
            self.write((width, height));
        }
        let from = self.n * SCROLL % height as usize;
        self.n += 1;
        let page = &self.page;
        Grabbed::Frame(self.pool.frame(width, height, PixelFormat::I420, |f| {
            f.timestamp_us = now_us();
            let (w, h) = (width as usize, height as usize);
            let (luma, chroma) = f.data.split_at_mut(w * h);
            luma.copy_from_slice(&page[from * w..][..w * h]);
            chroma.fill(128);
            let (u, v) = chroma.split_at_mut(w * h / 4);
            let side = h / 8;
            for (plane, c, w, h, side) in [
                (luma, 0, w, h, side),
                (u, 1, w / 2, h / 2, side / 2),
                (v, 2, w / 2, h / 2, side / 2),
            ] {
                for (y, row) in plane.chunks_exact_mut(w).enumerate() {
                    let at = match y {
                        y if y < side => 0,
                        y if y >= h - side => 2,
                        _ => continue,
                    };
                    row[..side].fill(COLORS[at][c]);
                    row[w - side..].fill(COLORS[at + 1][c]);
                }
            }
        }))
    }
}

/// The beeping microphone, as the sound of the system.
pub fn system_audio() -> CaptureResult {
    open(CaptureRequest::Microphone {
        id: "default".to_owned(),
        channels: 2,
        voice: false,
    })
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(drop)
        .map_err(|e| e.to_string())
}

fn camera(out: &TrackSource, format: CameraFormat, stop: &Stop) {
    let mut pool = FramePool::default();
    let period = Duration::from_secs_f64(1.0 / format.rate);
    let mut due = Instant::now();
    for n in 0u32.. {
        if stop.wait_until(due) {
            return;
        }
        if out.wanted() {
            let (w, h) = (format.width, format.height);
            let frame = pool.frame(w, h, PixelFormat::I420, |f| {
                f.timestamp_us = now_us();
                paint(f, n);
            });
            out.push_video(frame);
        }
        // Late (a busy machine): skip, as a camera does.
        due = (due + period).max(Instant::now());
    }
}

/// Green, red, blue, yellow.
const COLORS: [[u8; 3]; 4] = [[145, 54, 34], [81, 90, 240], [41, 240, 110], [210, 16, 146]];

/// Four quadrants (green, red, blue, yellow) and a white square that moves
/// along the middle, one tenth of the width per frame.
fn paint(frame: &mut VideoFrame, n: u32) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (luma, chroma) = frame.data.split_at_mut(w * h);
    let (u, v) = chroma.split_at_mut(cw * ch);
    for (plane, c, w, h) in [(luma, 0, w, h), (u, 1, cw, ch), (v, 2, cw, ch)] {
        let side = h / 5;
        let left = (n as usize % 10) * w / 10;
        let right = (left + side).min(w);
        let middle = (h - side) / 2..(h + side) / 2;
        for (y, row) in plane.chunks_exact_mut(w).enumerate() {
            let at = if y < h / 2 { 0 } else { 2 };
            let (a, b) = row.split_at_mut(w / 2);
            a.fill(COLORS[at][c]);
            b.fill(COLORS[at + 1][c]);
            if middle.contains(&y) {
                row[left..right].fill(if c == 0 { 235 } else { 128 });
            }
        }
    }
}

fn microphone(out: &TrackSource, channels: u16, stop: &Stop) {
    let period = Duration::from_secs_f64(AUDIO_BLOCK as f64 / f64::from(AUDIO_RATE));
    let start = (Instant::now(), now_us());
    for n in 0u32.. {
        // A block is there when its last sample was recorded.
        if stop.wait_until(start.0 + period * (n + 1)) {
            return;
        }
        if !out.wanted() {
            continue;
        }
        let first = n as usize * AUDIO_BLOCK;
        let samples = (first..first + AUDIO_BLOCK)
            .flat_map(|i| {
                let t = i % PERIOD;
                let s = if t < TONE_LEN {
                    let phase = t as f32 * TONE_HZ / AUDIO_RATE as f32;
                    TONE_LEVEL * (phase * std::f32::consts::TAU).sin()
                } else {
                    0.0
                };
                std::iter::repeat_n(s, usize::from(channels))
            })
            .collect();
        out.push_audio(Arc::new(AudioBlock {
            channels,
            timestamp_us: start.1 + (period * n).as_micros() as i64,
            samples,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::tracks::{Sample, Track};

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn the_camera_runs_until_its_last_track_stops() {
        let format = camera_formats(CAMERA)[2];
        let source = open(CaptureRequest::Camera {
            id: CAMERA.into(),
            format,
        })
        .unwrap();
        let track = Track::new(&source);
        let reader = track.reader(2, None);
        let mut last = i64::MIN;
        for _ in 0..3 {
            let Some(Sample::Video(f)) = reader.next(LONG) else {
                panic!("no frame");
            };
            assert_eq!((f.width, f.height), (320, 240));
            assert!(f.timestamp_us > last);
            last = f.timestamp_us;
            let mut rgba = Vec::new();
            crate::yuv::to_rgba(&f, &mut rgba);
            let px = |x: usize, y: usize| &rgba[(y * 320 + x) * 4..][..3];
            assert!(
                px(0, 0)[1] > 200 && px(0, 0)[0] < 50,
                "green {:?}",
                px(0, 0)
            );
            assert!(px(319, 0)[0] > 200 && px(319, 0)[1] < 50, "red");
            assert!(px(0, 239)[2] > 200 && px(0, 239)[0] < 50, "blue");
        }
        // The thread holds the source; it leaves when the track stops.
        assert!(Arc::strong_count(&source) >= 3);
        track.stop();
        drop((track, reader));
        let deadline = Instant::now() + LONG;
        while Arc::strong_count(&source) > 1 {
            assert!(Instant::now() < deadline, "the thread stays");
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_microphone_beeps() {
        let source = open(CaptureRequest::Microphone {
            id: "default".into(),
            channels: 2,
            voice: true,
        })
        .unwrap();
        let track = Track::new(&source);
        let reader = track.reader(200, None);
        let (mut peak, mut frames) = (0.0f32, 0);
        while frames < PERIOD {
            let Some(Sample::Audio(b)) = reader.next(LONG) else {
                panic!("no sound");
            };
            assert_eq!((b.channels, b.frames()), (2, AUDIO_BLOCK));
            peak = b.samples.iter().fold(peak, |m, s| m.max(s.abs()));
            frames += b.frames();
        }
        assert!((0.45..=0.5).contains(&peak), "{peak}");
    }

    #[test]
    fn unknown_devices_do_not_open() {
        let format = CameraFormat {
            width: 33,
            height: 33,
            rate: RATE,
        };
        let id = CAMERA.to_owned();
        assert!(open(CaptureRequest::Camera { id, format }).is_err());
        let id = "9".to_owned();
        let mic = CaptureRequest::Microphone {
            id,
            channels: 1,
            voice: true,
        };
        assert!(open(mic).is_err());
    }
}
