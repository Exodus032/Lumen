//! Pictures: a thread that reads a track and encodes VP8 within a bitrate,
//! and one that decodes and feeds a track.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use lumen_common::tracks::{PixelFormat, Sample, Track, TrackSource, VideoFrame, now_us};
use vp8_encoder::{Encoder, EncoderConfig, Picture};

use super::Encoded;

const STACK: usize = 1 << 20;
const MAX_RATE: u32 = 30;

/// What the network thread tells the encoder.
pub(crate) struct Control {
    pub bitrate: AtomicU32,
    pub key: AtomicBool,
    /// `scaleResolutionDownBy` × 1000.
    pub scale: AtomicU32,
    /// `maxFramerate`.
    pub rate: AtomicU32,
    stop: AtomicBool,
}

/// Stops its thread when dropped.
pub(crate) struct VideoSender {
    pub control: Arc<Control>,
}

impl Drop for VideoSender {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
    }
}

impl VideoSender {
    pub fn start(
        track: Arc<Track>,
        bitrate: u32,
        out: impl Fn(Encoded) -> bool + Send + 'static,
    ) -> Option<VideoSender> {
        let control = Arc::new(Control {
            bitrate: AtomicU32::new(bitrate),
            key: AtomicBool::new(false),
            scale: AtomicU32::new(1000),
            rate: AtomicU32::new(MAX_RATE),
            stop: AtomicBool::new(false),
        });
        let shared = Arc::clone(&control);
        thread::Builder::new()
            .name("lumen-rtc-camera".into())
            .stack_size(STACK)
            .spawn(move || send_video(&track, &shared, &out))
            .ok()?;
        Some(VideoSender { control })
    }
}

/// `frame` as tight I420.
fn i420(frame: &Arc<VideoFrame>) -> Arc<VideoFrame> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut data = Vec::with_capacity(PixelFormat::I420.size(frame.width, frame.height));
    match frame.format {
        PixelFormat::I420 => return Arc::clone(frame),
        PixelFormat::Nv12 => {
            let (y, uv) = frame.data.split_at(w * h);
            data.extend_from_slice(y);
            data.extend(uv.iter().step_by(2));
            data.extend(uv.iter().skip(1).step_by(2));
        }
        PixelFormat::Rgba => {
            // BT.601, limited range, in 1/256.
            let px = |x: usize, y: usize| {
                let p = &frame.data[4 * (y * w + x)..][..3];
                [i32::from(p[0]), i32::from(p[1]), i32::from(p[2])]
            };
            for p in frame.data.chunks_exact(4) {
                let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
                data.push((((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8);
            }
            let mut plane = |cr: i32, cg: i32, cb: i32| {
                for y in 0..ch {
                    for x in 0..cw {
                        let (x0, y0) = (2 * x, 2 * y);
                        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                        let all = [px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1)];
                        let sum = |c: usize| all.iter().map(|p| p[c]).sum::<i32>();
                        let v = (cr * sum(0) + cg * sum(1) + cb * sum(2) + 512) >> 10;
                        data.push((v + 128) as u8);
                    }
                }
            };
            plane(-38, -74, 112);
            plane(112, -94, -18);
        }
    }
    Arc::new(VideoFrame {
        width: frame.width,
        height: frame.height,
        format: PixelFormat::I420,
        bt709: frame.bt709,
        timestamp_us: frame.timestamp_us,
        data,
    })
}

/// Pixels worth encoding at a bitrate (what Chrome's quality scaler ends up
/// with, roughly).
fn pixels_for(bitrate: u32) -> u32 {
    match bitrate {
        0..150_000 => 320 * 180,
        150_000..350_000 => 480 * 270,
        350_000..700_000 => 640 * 360,
        700_000..1_200_000 => 960 * 540,
        _ => 1280 * 720,
    }
}

/// The size to encode `w`×`h` at within `pixels`, keeping the shape.
fn fit(w: u32, h: u32, pixels: u32) -> (u32, u32) {
    let have = u64::from(w) * u64::from(h);
    if have <= u64::from(pixels) {
        return (w, h);
    }
    let by = (f64::from(pixels) / have as f64).sqrt();
    let even = |v: u32| ((f64::from(v) * by / 2.0).round() as u32 * 2).max(2);
    (even(w), even(h))
}

fn send_video(track: &Arc<Track>, control: &Control, out: &dyn Fn(Encoded) -> bool) {
    let reader = track.reader(2, None);
    let mut encoder: Option<Encoder> = None;
    let mut rates = (0, 0);
    let mut last: Option<Arc<VideoFrame>> = None;
    let mut due = 0i64;
    // What the processor manages, learned from how long frames take.
    let mut affordable = u32::MAX;
    let mut busy_ms = 0.0f64;
    let mut interval = 1_000_000.0 / f64::from(MAX_RATE);
    let mut pixels = 0;
    while !control.stop.load(Ordering::Acquire) {
        let next = reader.next(Duration::from_millis(100));
        let fresh = match reader.latest().or(next) {
            Some(Sample::Video(f)) if f.width > 0 && f.height > 0 => Some(f),
            _ if reader.finished() => return,
            _ => None,
        };
        let key = control.key.load(Ordering::Acquire);
        let frame = match (fresh, &last) {
            (Some(f), _) => f,
            // A still picture is sent again to whoever missed it.
            (None, Some(f)) if key => {
                let mut again = VideoFrame::clone(f);
                again.timestamp_us = now_us();
                Arc::new(again)
            }
            _ => continue,
        };
        let max_rate = control.rate.load(Ordering::Relaxed).clamp(1, MAX_RATE);
        let step = 1_000_000 / i64::from(max_rate);
        if frame.timestamp_us + step / 8 < due && due - frame.timestamp_us <= step {
            continue;
        }
        if let Some(l) = &last {
            let gap = (frame.timestamp_us - l.timestamp_us).clamp(1_000, 1_000_000) as f64;
            interval += (gap - interval) / 8.0;
        }
        due = (due + step).max(frame.timestamp_us + step / 2);
        let bitrate = control.bitrate.load(Ordering::Relaxed).max(30_000);
        // Sizes change with some reluctance: each change costs a key frame.
        let ideal = pixels_for(bitrate).min(affordable);
        if ideal > pixels && pixels_for(bitrate - bitrate / 5).min(affordable) > pixels
            || ideal < pixels && pixels_for(bitrate + bitrate / 10).min(affordable) < pixels
        {
            pixels = ideal;
        }
        let scale = f64::from(control.scale.load(Ordering::Relaxed)).max(1000.0) / 1000.0;
        let wanted = |v: u32| ((f64::from(v) / scale) as u32).max(1);
        let (w, h) = fit(wanted(frame.width), wanted(frame.height), pixels.max(1));
        last = Some(Arc::clone(&frame));
        let started = Instant::now();
        let picture = if (w, h) == (frame.width, frame.height) {
            i420(&frame)
        } else {
            i420(&Arc::new(frame.crop_and_scale(w, h)))
        };
        let fps = ((1_000_000.0 / interval).round() as u32).clamp(1, max_rate);
        let same = encoder
            .as_ref()
            .is_some_and(|e| (e.config().width, e.config().height) == (w, h));
        if !same {
            let config = EncoderConfig::new(w, h, fps, bitrate).with_keyframe_interval(None);
            encoder = Encoder::new(config).ok();
            rates = (bitrate, fps);
        }
        let Some(e) = &mut encoder else { return };
        if rates.0.abs_diff(bitrate) > rates.0 / 20 || rates.1.abs_diff(fps) > 2 {
            rates = (bitrate, fps);
            e.set_rates(bitrate, fps);
        }
        let key = control.key.swap(false, Ordering::AcqRel);
        let Some(p) = Picture::from_i420(&picture.data, w, h) else {
            continue;
        };
        let Ok(encoded) = e.encode(&p, key) else {
            encoder = None;
            continue;
        };
        let took = started.elapsed().as_secs_f64() * 1000.0;
        busy_ms += (took - busy_ms) / 16.0;
        if busy_ms > 0.7 * interval / 1000.0 && w * h > 320 * 180 {
            affordable = w * h / 2;
            busy_ms /= 2.0;
        } else if busy_ms < 0.15 * interval / 1000.0 && affordable != u32::MAX {
            affordable = affordable.saturating_mul(2);
        }
        let Some(encoded) = encoded else {
            if key {
                control.key.store(true, Ordering::Release);
            }
            continue;
        };
        let sent = out(Encoded {
            key: encoded.keyframe,
            data: encoded.data,
            timestamp: (frame.timestamp_us * 9 / 100) as u32,
            level: None,
            size: (w, h),
        });
        if !sent {
            return;
        }
    }
}

// --------------------------------------------------------------- receiving

#[derive(Default)]
pub(crate) struct VideoStats {
    pub decoded: AtomicU64,
    pub keys: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
}

/// Ends its thread when dropped.
pub(crate) struct VideoReceiver {
    tx: SyncSender<Vec<u8>>,
    pub stats: Arc<VideoStats>,
}

impl VideoReceiver {
    /// `lost` runs when a key frame is needed.
    pub fn start(
        source: Arc<TrackSource>,
        lost: impl Fn() + Send + 'static,
    ) -> Option<VideoReceiver> {
        let (tx, rx) = mpsc::sync_channel(16);
        let stats = Arc::new(VideoStats::default());
        let shared = Arc::clone(&stats);
        thread::Builder::new()
            .name("lumen-rtc-picture".into())
            .stack_size(STACK)
            .spawn(move || show(&source, &rx, &shared, &lost))
            .ok()?;
        Some(VideoReceiver { tx, stats })
    }

    /// `false`: the decoder cannot keep up; go on with a key frame.
    pub fn push(&self, frame: Vec<u8>) -> bool {
        !matches!(self.tx.try_send(frame), Err(TrySendError::Full(_)))
    }
}

/// Pictures held back at most.
const MAX_HELD: usize = 300;

fn show(source: &TrackSource, rx: &Receiver<Vec<u8>>, stats: &VideoStats, lost: &dyn Fn()) {
    let mut decoder = vp8_decoder::Decoder::new();
    // Encoded pictures with their arrival, while they are held back.
    let mut held: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    loop {
        let due = held.front().map(|(at, _)| *at + source.hold());
        let now = Instant::now();
        let data = match due {
            Some(due) if due <= now || held.len() >= MAX_HELD => {
                held.pop_front().expect("a picture").1
            }
            // (The hold may change meanwhile.)
            Some(due) => {
                match rx.recv_timeout((due - now).min(Duration::from_millis(50))) {
                    Ok(data) => held.push_back((Instant::now(), data)),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }
            None => {
                let Ok(data) = rx.recv() else { return };
                held.push_back((Instant::now(), data));
                continue;
            }
        };
        match decoder.decode(&data) {
            Ok(Some(p)) => {
                let (width, height) = (p.width, p.height);
                let mut out = Vec::with_capacity(PixelFormat::I420.size(width, height));
                p.write_i420(&mut out);
                stats.decoded.fetch_add(1, Ordering::Relaxed);
                stats.width.store(width, Ordering::Relaxed);
                stats.height.store(height, Ordering::Relaxed);
                if data.first().is_some_and(|b| b & 1 == 0) {
                    stats.keys.fetch_add(1, Ordering::Relaxed);
                }
                source.push_video(Arc::new(VideoFrame {
                    width,
                    height,
                    format: PixelFormat::I420,
                    bt709: false,
                    timestamp_us: now_us(),
                    data: out,
                }));
            }
            Ok(None) => {}
            Err(_) => {
                decoder.reset();
                lost();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_convert_and_fit() {
        let rgba = |w: u32, h: u32, c: [u8; 4]| {
            Arc::new(VideoFrame {
                width: w,
                height: h,
                format: PixelFormat::Rgba,
                bt709: false,
                timestamp_us: 0,
                data: c.repeat((w * h) as usize),
            })
        };
        let red = i420(&rgba(3, 3, [255, 0, 0, 255]));
        assert_eq!(red.data.len(), PixelFormat::I420.size(3, 3));
        assert_eq!((red.data[0], red.data[9], red.data[13]), (82, 90, 240));
        let nv12 = Arc::new(VideoFrame {
            format: PixelFormat::Nv12,
            data: vec![1, 2, 3, 4, 5, 6],
            ..VideoFrame::black(2, 2, PixelFormat::Nv12, 0)
        });
        assert_eq!(i420(&nv12).data, [1, 2, 3, 4, 5, 6]);
        assert_eq!(fit(1920, 1080, 640 * 360), (640, 360));
        assert_eq!(fit(320, 240, 640 * 360), (320, 240));
        assert_eq!(fit(1, 5000, 100), (2, 708));
    }
}
