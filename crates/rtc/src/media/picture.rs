//! Pictures: a thread that reads a track and encodes it (VP8, H.264) within
//! a bitrate, and one that decodes and feeds a track.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use lumen_common::tracks::{PixelFormat, Sample, Track, TrackSource, VideoFrame, now_us};
use vp8_encoder::{Encoder, EncoderConfig, Picture};

#[cfg(windows)]
use lumen_media::{
    call::{Decoder as SystemDecoder, Format},
    encode::{H264Config, H264Encoder},
};

use super::{Codec, Encoded};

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
    /// `layer`: one of several sizes, which the peer counts on.
    pub fn start(
        track: Arc<Track>,
        codec: Codec,
        bitrate: u32,
        layer: bool,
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
            .spawn(move || send_video(&track, codec, layer, &shared, &out))
            .ok()?;
        Some(VideoSender { control })
    }
}

/// `frame` as tight I420 in BT.601, the only matrix of VP8.
fn i420(frame: &Arc<VideoFrame>) -> Arc<VideoFrame> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut data = Vec::with_capacity(PixelFormat::I420.size(frame.width, frame.height));
    match frame.format {
        PixelFormat::I420 if !frame.bt709 => return Arc::clone(frame),
        PixelFormat::I420 => data.extend_from_slice(&frame.data),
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
    if frame.bt709 && frame.format != PixelFormat::Rgba {
        lumen_media::yuv::rematrix(&mut data, PixelFormat::I420, w, h, false);
    }
    Arc::new(VideoFrame {
        width: frame.width,
        height: frame.height,
        format: PixelFormat::I420,
        bt709: false,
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

/// Encodes one size of picture.
enum Coder {
    Vp8(Box<Encoder>),
    #[cfg(windows)]
    H264 {
        encoder: Box<H264Encoder>,
        size: (u32, u32),
        nv12: Vec<u8>,
    },
}

/// An encoded picture: its data and whether it is a key frame.
type Coded = (Vec<u8>, bool);

impl Coder {
    fn new(codec: Codec, (w, h): (u32, u32), fps: u32, bitrate: u32) -> Option<Coder> {
        match codec {
            #[cfg(windows)]
            Codec::H264(profile) => {
                let encoder = H264Encoder::new(H264Config {
                    width: w,
                    height: h,
                    rate: fps.into(),
                    bitrate,
                    // (Key frames come when they are asked for.)
                    gop: 1 << 16,
                    // (Chrome reads H.264 of calls so.)
                    bt709: true,
                    profile,
                    live: true,
                });
                Some(Coder::H264 {
                    encoder: Box::new(encoder.ok()?),
                    size: (w, h),
                    nv12: Vec::new(),
                })
            }
            Codec::Vp8 => {
                let config = EncoderConfig::new(w, h, fps, bitrate).with_keyframe_interval(None);
                Encoder::new(config).ok().map(|e| Coder::Vp8(Box::new(e)))
            }
            _ => None,
        }
    }

    /// The size `codec` takes for `w`×`h`.
    fn size_for(codec: Codec, (w, h): (u32, u32)) -> (u32, u32) {
        match codec {
            // (The system's encoder wants even sides of at least 48.)
            Codec::H264(_) => ((w & !1).max(48), (h & !1).max(48)),
            _ => (w, h),
        }
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Coder::Vp8(e) => (e.config().width, e.config().height),
            #[cfg(windows)]
            Coder::H264 { size, .. } => *size,
        }
    }

    fn set_rates(&mut self, bitrate: u32, fps: u32) {
        match self {
            Coder::Vp8(e) => e.set_rates(bitrate, fps),
            #[cfg(windows)]
            Coder::H264 { encoder, .. } => encoder.set_bitrate(bitrate),
        }
    }

    /// `None`: left out to keep the bitrate. An error: start afresh.
    fn encode(&mut self, frame: &Arc<VideoFrame>, key: bool) -> Result<Option<Coded>, ()> {
        match self {
            Coder::Vp8(e) => {
                let picture = i420(frame);
                let (w, h) = (frame.width, frame.height);
                let Some(p) = Picture::from_i420(&picture.data, w, h) else {
                    return Ok(None);
                };
                let coded = e.encode(&p, key).map_err(|_| ())?;
                Ok(coded.map(|c| (c.data, c.keyframe)))
            }
            #[cfg(windows)]
            Coder::H264 { encoder, nv12, .. } => {
                lumen_media::yuv::to_nv12(frame, true, nv12);
                let mut out = Vec::new();
                let at = frame.timestamp_us;
                encoder.encode(nv12, at, key, &mut out).map_err(|_| ())?;
                let key = out.iter().any(|p| p.key);
                let data = match out.len() {
                    0 => return Ok(None),
                    1 => out.remove(0).data,
                    _ => out.into_iter().flat_map(|p| p.data).collect(),
                };
                Ok(Some((data, key)))
            }
        }
    }
}

/// Largest shared screen that is sent as it is.
const SCREEN: u32 = 1920 * 1200;
/// A still screen is sent again so often, to become sharp.
const REFINE: u32 = 4;
const REFINE_AFTER: i64 = 250_000;

/// Pictures per second worth sending of a screen: it stays readable, and
/// what is missing for that is taken from its movement.
fn screen_rate(bitrate: u32) -> u32 {
    match bitrate {
        0..300_000 => 5,
        300_000..700_000 => 10,
        700_000..1_500_000 => 15,
        _ => MAX_RATE,
    }
}

fn send_video(
    track: &Arc<Track>,
    codec: Codec,
    layer: bool,
    control: &Control,
    out: &dyn Fn(Encoded) -> bool,
) {
    let reader = track.reader(2, None);
    let mut coder: Option<Coder> = None;
    let mut rates = (0, 0);
    let mut last: Option<Arc<VideoFrame>> = None;
    let mut due = 0i64;
    // What the processor manages, learned from how long frames take.
    let mut affordable = u32::MAX;
    let mut busy_ms = 0.0f64;
    let mut interval = 1_000_000.0 / f64::from(MAX_RATE);
    let mut pixels = 0;
    // Times the last picture was sent again, and when it was sent.
    let (mut refined, mut sent_us) = (REFINE, 0);
    while !control.stop.load(Ordering::Acquire) {
        let next = reader.next(Duration::from_millis(100));
        let fresh = match reader.latest().or(next) {
            Some(Sample::Video(f)) if f.width > 0 && f.height > 0 => Some(f),
            _ if reader.finished() => return,
            _ => None,
        };
        if control.bitrate.load(Ordering::Relaxed) == 0 {
            // This layer rests; it comes back with a key frame.
            if fresh.is_some() {
                last = fresh;
            }
            control.key.store(true, Ordering::Release);
            continue;
        }
        let detailed = track.detailed();
        let key = control.key.load(Ordering::Acquire);
        let blurred = detailed && refined < REFINE && now_us() - sent_us > REFINE_AFTER;
        let (frame, again) = match (fresh, &last) {
            (Some(f), _) => (f, false),
            // A still picture is sent again to whoever missed it.
            (None, Some(f)) if key || blurred => {
                let mut again = VideoFrame::clone(f);
                again.timestamp_us = now_us();
                (Arc::new(again), true)
            }
            _ => continue,
        };
        let bitrate = control.bitrate.load(Ordering::Relaxed).max(30_000);
        let mut max_rate = control.rate.load(Ordering::Relaxed).clamp(1, MAX_RATE);
        let mut step = 1_000_000 / i64::from(max_rate);
        if detailed {
            max_rate = max_rate.min(screen_rate(bitrate));
            // (Two thirds of a processor at most.)
            step = (1_000_000 / i64::from(max_rate)).max((busy_ms * 1500.0) as i64);
        }
        if !again && frame.timestamp_us + step / 8 < due && due - frame.timestamp_us <= step {
            // The last picture of a movement must not get lost.
            if detailed {
                last = Some(frame);
                refined = 0;
            }
            continue;
        }
        if let Some(l) = last.as_ref().filter(|_| !again) {
            let gap = (frame.timestamp_us - l.timestamp_us).clamp(1_000, 1_000_000) as f64;
            interval += (gap.max(step as f64) - interval) / 8.0;
        }
        due = (due + step).max(frame.timestamp_us + step / 2);
        // Sizes change with some reluctance: each change costs a key frame.
        let ideal = if layer {
            u32::MAX
        } else if detailed {
            SCREEN
        } else {
            pixels_for(bitrate).min(affordable)
        };
        if ideal > pixels
            && (detailed || layer || pixels_for(bitrate - bitrate / 5).min(affordable) > pixels)
            || ideal < pixels && pixels_for(bitrate + bitrate / 10).min(affordable) < pixels
        {
            pixels = ideal;
        }
        let scale = f64::from(control.scale.load(Ordering::Relaxed)).max(1000.0) / 1000.0;
        let wanted = |v: u32| ((f64::from(v) / scale) as u32).max(1);
        let size = fit(wanted(frame.width), wanted(frame.height), pixels.max(1));
        let (w, h) = Coder::size_for(codec, size);
        last = Some(Arc::clone(&frame));
        refined = if again { refined + 1 } else { 0 };
        sent_us = now_us();
        let started = Instant::now();
        let picture = if (w, h) == (frame.width, frame.height) {
            Arc::clone(&frame)
        } else {
            Arc::new(frame.crop_and_scale(w, h))
        };
        let fps = ((1_000_000.0 / interval).round() as u32).clamp(1, max_rate);
        if coder.as_ref().is_none_or(|c| c.size() != (w, h)) {
            coder = Coder::new(codec, (w, h), fps, bitrate);
            rates = (bitrate, fps);
        }
        let Some(c) = &mut coder else { return };
        if rates.0.abs_diff(bitrate) > rates.0 / 20 || rates.1.abs_diff(fps) > 2 {
            rates = (bitrate, fps);
            c.set_rates(bitrate, fps);
        }
        let key = control.key.swap(false, Ordering::AcqRel);
        let Ok(coded) = c.encode(&picture, key) else {
            coder = None;
            continue;
        };
        let took = started.elapsed().as_secs_f64() * 1000.0;
        busy_ms += (took - busy_ms) / 16.0;
        if !detailed {
            if busy_ms > 0.7 * interval / 1000.0 && w * h > 320 * 180 {
                affordable = w * h / 2;
                busy_ms /= 2.0;
            } else if busy_ms < 0.15 * interval / 1000.0 && affordable != u32::MAX {
                affordable = affordable.saturating_mul(2);
            }
        }
        let Some((data, made_key)) = coded else {
            if key {
                control.key.store(true, Ordering::Release);
            }
            continue;
        };
        let sent = out(Encoded {
            key: made_key,
            data,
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

/// A frame as it came.
pub(crate) struct CodedFrame {
    pub codec: Codec,
    pub key: bool,
    /// The matrix, if the sender said one; else what the codec means.
    pub bt709: Option<bool>,
    pub data: Vec<u8>,
}

/// Ends its thread when dropped.
pub(crate) struct VideoReceiver {
    tx: SyncSender<CodedFrame>,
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
    pub fn push(&self, frame: CodedFrame) -> bool {
        !matches!(self.tx.try_send(frame), Err(TrySendError::Full(_)))
    }
}

/// Pictures held back at most.
const MAX_HELD: usize = 300;

/// The decoder of what comes now; the peer may change the codec.
enum Decoding {
    Vp8(Box<vp8_decoder::Decoder>),
    #[cfg(windows)]
    System(Codec, Box<SystemDecoder>),
}

impl Decoding {
    fn takes(&self, codec: Codec) -> bool {
        match self {
            Decoding::Vp8(_) => codec == Codec::Vp8,
            #[cfg(windows)]
            Decoding::System(own, _) => *own == codec,
        }
    }

    fn new(codec: Codec) -> Decoding {
        match codec {
            #[cfg(windows)]
            Codec::H264(_) => Decoding::System(codec, Box::new(SystemDecoder::new(Format::H264))),
            #[cfg(windows)]
            Codec::Vp9 => Decoding::System(codec, Box::new(SystemDecoder::new(Format::Vp9))),
            _ => Decoding::Vp8(Box::new(vp8_decoder::Decoder::new())),
        }
    }

    /// `false`: only a key frame helps now.
    fn decode(&mut self, data: &[u8], show: &mut dyn FnMut(VideoFrame)) -> bool {
        match self {
            Decoding::Vp8(decoder) => match decoder.decode(data) {
                Ok(Some(p)) => {
                    let (width, height) = (p.width, p.height);
                    let mut out = Vec::with_capacity(PixelFormat::I420.size(width, height));
                    p.write_i420(&mut out);
                    show(VideoFrame {
                        width,
                        height,
                        format: PixelFormat::I420,
                        bt709: false,
                        timestamp_us: now_us(),
                        data: out,
                    });
                    true
                }
                Ok(None) => true,
                Err(_) => {
                    decoder.reset();
                    false
                }
            },
            #[cfg(windows)]
            Decoding::System(_, decoder) => decoder.decode(data, show).is_ok(),
        }
    }
}

fn show(source: &TrackSource, rx: &Receiver<CodedFrame>, stats: &VideoStats, lost: &dyn Fn()) {
    let mut decoder: Option<Decoding> = None;
    // Encoded pictures with their arrival, while they are held back.
    let mut held: VecDeque<(Instant, CodedFrame)> = VecDeque::new();
    loop {
        let due = held.front().map(|(at, _)| *at + source.hold());
        let now = Instant::now();
        let frame = match due {
            Some(due) if due <= now || held.len() >= MAX_HELD => {
                held.pop_front().expect("a picture").1
            }
            // (The hold may change meanwhile.)
            Some(due) => {
                match rx.recv_timeout((due - now).min(Duration::from_millis(50))) {
                    Ok(frame) => held.push_back((Instant::now(), frame)),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }
            None => {
                let Ok(frame) = rx.recv() else { return };
                held.push_back((Instant::now(), frame));
                continue;
            }
        };
        if !decoder.as_ref().is_some_and(|d| d.takes(frame.codec)) {
            decoder = Some(Decoding::new(frame.codec));
        }
        let decoder = decoder.as_mut().expect("just made");
        let mut key = frame.key;
        let fine = decoder.decode(&frame.data, &mut |mut picture| {
            picture.bt709 = frame.bt709.unwrap_or(picture.bt709);
            stats.decoded.fetch_add(1, Ordering::Relaxed);
            stats.width.store(picture.width, Ordering::Relaxed);
            stats.height.store(picture.height, Ordering::Relaxed);
            if std::mem::take(&mut key) {
                stats.keys.fetch_add(1, Ordering::Relaxed);
            }
            source.push_video(Arc::new(picture));
        });
        if !fine {
            lost();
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
