//! `MediaRecorder`: live tracks into a file.
//!
//! One thread per recording reads the tracks, encodes with the system's
//! encoders (`sys::encode`: H.264 and AAC; PCM needs none) and writes MP4 or
//! WebM/Matroska. Without a time slice the file stays in memory until the
//! end, which lets it state its duration and, in Matroska, its cues.
//!
//! Windows has no VP8, VP9 or Opus encoder, so `video/webm` holds H.264 and
//! PCM (Chrome writes such files, too, when asked for `codecs=h264,pcm`); the
//! types that name an encoder we lack are refused.

pub mod h264;
mod mp4;
mod mux;
mod webm;

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lumen_common::Error;
use lumen_common::media::{MediaRecorder, RecorderEvent, RecorderOptions};
use lumen_common::tracks::{
    AUDIO_RATE, AudioBlock, Sample, TrackNotify, TrackReader, VideoFrame, now_us,
};

use crate::encode::{AacEncoder, H264Config, H264Encoder, Packet};
use mux::{AudioCoding, AudioTrack, Frame, Muxer, Tracks, VideoTrack};

/// Frames per second the encoder expects (it follows the timestamps).
const RATE: f64 = 30.0;
/// Frames between key frames.
const GOP: u32 = 90;
/// Coded media collected before a fragment is written at a key frame, and at
/// any frame.
const FRAGMENT_US: i64 = 1_000_000;
const LONG_FRAGMENT_US: i64 = 5_000_000;
/// Sound this much later than expected leaves silence.
const GAP_US: i64 = 50_000;
/// How long a file waits for the first sample of a silent track.
const PATIENCE: Duration = Duration::from_secs(1);
/// The encoder's smallest picture.
const MIN_SIDE: u32 = 48;
const MAX_SIZE: (u32, u32) = (4096, 2304);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Mp4,
    Matroska,
}

/// A type this module can write.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Format {
    container: Container,
    /// The type as given, for the file's own.
    essence: String,
    video: bool,
    /// H.264 `profile_idc`.
    profile: u8,
    pcm: bool,
}

impl Format {
    fn parse(mime: &str) -> Option<Format> {
        let (essence, rest) = mime.split_once(';').unwrap_or((mime, ""));
        let essence = essence.trim();
        // (Chrome compares MP4 types by case, the others not.)
        let (container, video) = match essence.to_ascii_lowercase().as_str() {
            "" if rest.is_empty() => (Container::Mp4, true),
            "video/mp4" if essence == "video/mp4" => (Container::Mp4, true),
            "audio/mp4" if essence == "audio/mp4" => (Container::Mp4, false),
            "video/webm" | "video/x-matroska" | "video/matroska" => (Container::Matroska, true),
            "audio/webm" | "audio/x-matroska" | "audio/matroska" => (Container::Matroska, false),
            _ => return None,
        };
        let mut format = Format {
            container,
            essence: essence.to_owned(),
            video,
            profile: 0x42,
            pcm: container == Container::Matroska,
        };
        for parameter in split_quoted(rest, ';') {
            let (name, value) = parameter.split_once('=').unwrap_or((&parameter, ""));
            if !name.trim().eq_ignore_ascii_case("codecs") {
                continue;
            }
            let codecs = value.trim().trim_matches('"');
            for codec in codecs.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                format.codec(codec)?;
            }
        }
        Some(format)
    }

    fn codec(&mut self, codec: &str) -> Option<()> {
        match self.container {
            Container::Mp4 => match codec {
                "avc1" if self.video => {}
                "mp4a.40.2" => {}
                _ => {
                    let code = codec.strip_prefix("avc1.").filter(|_| self.video)?;
                    let hex = code.len() == 6 && code.bytes().all(|b| b.is_ascii_hexdigit());
                    let profile = u8::from_str_radix(code.get(..2).filter(|_| hex)?, 16).ok()?;
                    if ![0x42, 0x4D, 0x64].contains(&profile) {
                        return None;
                    }
                    self.profile = profile;
                }
            },
            Container::Matroska => {
                let name = codec.split('.').next().unwrap_or("");
                match name.to_ascii_lowercase().as_str() {
                    "h264" | "avc1" if self.video => {}
                    "pcm" => {}
                    _ => return None,
                }
            }
        }
        Some(())
    }

    /// The type of the file for a stream with these tracks.
    fn actual(&self, video: Option<&str>, audio: bool) -> String {
        let essence = match (self.essence.as_str(), video) {
            ("", Some(_)) => "video/mp4",
            ("", None) => "audio/mp4",
            // H.264 is not part of WebM.
            (_, Some(_)) if self.container == Container::Matroska => "video/x-matroska",
            (essence, _) => essence,
        };
        let sound = match (audio, self.pcm) {
            (false, _) => "",
            (true, true) => "pcm",
            (true, false) => "mp4a.40.2",
        };
        let codecs: Vec<&str> = [video.unwrap_or(""), sound]
            .into_iter()
            .filter(|c| !c.is_empty())
            .collect();
        format!("{essence};codecs={}", codecs.join(","))
    }
}

/// Split at `at` outside of double quotes.
fn split_quoted(text: &str, at: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    for c in text.chars() {
        quoted ^= c == '"';
        if c == at && !quoted {
            parts.push(String::new());
        } else if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts
}

/// See [`lumen_common::media::MediaService::recorder_type`].
pub fn recorder_type(mime: &str, video: bool, audio: bool) -> Option<String> {
    let format = Format::parse(mime)?;
    if video && !format.video {
        return None;
    }
    Some(format.actual(video.then_some("avc1"), audio))
}

#[derive(Default)]
struct Control {
    /// Since when (track time); `None`: recording.
    paused: Option<i64>,
    /// Closed pauses the thread has not seen.
    pauses: Vec<(i64, i64)>,
    flush: bool,
    stop: bool,
    discard: bool,
    woken: bool,
}

#[derive(Default)]
struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
}

impl Shared {
    fn change(&self, change: impl FnOnce(&mut Control)) {
        let mut control = lock(&self.control);
        change(&mut control);
        control.woken = true;
        drop(control);
        self.wake.notify_all();
    }
}

struct Recorder {
    shared: Arc<Shared>,
}

impl MediaRecorder for Recorder {
    fn pause(&self) {
        self.shared.change(|c| {
            c.paused.get_or_insert_with(now_us);
        });
    }

    fn resume(&self) {
        self.shared.change(|c| {
            if let Some(since) = c.paused.take() {
                c.pauses.push((since, now_us()));
            }
        });
    }

    fn flush(&self) {
        self.shared.change(|c| c.flush = true);
    }

    fn stop(&self) {
        self.shared.change(|c| c.stop = true);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shared.change(|c| c.discard = !c.stop);
    }
}

/// Start recording; `event` runs on the recorder's thread.
pub fn start(
    options: RecorderOptions,
    event: Box<dyn Fn(RecorderEvent) + Send>,
) -> Result<Box<dyn MediaRecorder>, Error> {
    let unsupported = || Error::Other("the recording's type is not supported".to_owned());
    let format = Format::parse(&options.mime).ok_or_else(unsupported)?;
    if options.video.is_some() && !format.video {
        return Err(unsupported());
    }
    let shared = Arc::new(Shared::default());
    let notify: TrackNotify = {
        let shared = Arc::downgrade(&shared);
        Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.change(|_| {});
            }
        })
    };
    // Subscribed here, so nothing after `start()` is missed.
    let read = |track: &Arc<lumen_common::tracks::Track>, queue| {
        track.reader(queue, Some(Arc::clone(&notify)))
    };
    let video = options.video.as_ref().map(|t| read(t, 12));
    let audio = options.audio.as_ref().map(|t| read(t, 200));
    let run_shared = Arc::clone(&shared);
    // (The encoders stay on their thread.)
    let run = move || {
        let session = Session {
            video,
            audio,
            writer: Writer::new(format, &options),
            slice: options.timeslice,
            event,
        };
        session.run(&run_shared);
    };
    std::thread::Builder::new()
        .name("lumen-recorder".to_owned())
        .spawn(run)
        .map_err(|e| Error::Other(e.to_string()))?;
    Ok(Box::new(Recorder { shared }))
}

struct Session {
    video: Option<TrackReader>,
    audio: Option<TrackReader>,
    writer: Writer,
    slice: Option<Duration>,
    event: Box<dyn Fn(RecorderEvent) + Send>,
}

impl Session {
    fn run(mut self, shared: &Shared) {
        match self.record(shared) {
            Ok(true) => (self.event)(RecorderEvent::Stopped),
            Ok(false) => {}
            Err(e) => {
                (self.event)(RecorderEvent::Error(e.to_string()));
                (self.event)(RecorderEvent::Data(Vec::new()));
                (self.event)(RecorderEvent::Stopped);
            }
        }
    }

    /// True: the file is complete.
    fn record(&mut self, shared: &Shared) -> Result<bool, Error> {
        let started = Instant::now();
        let mut due = self.slice.map(|s| started + s);
        let mut told = false;
        // Pauses still to be cut out.
        let mut cuts: Vec<(i64, i64)> = Vec::new();
        loop {
            let (stop, flush);
            {
                let control = lock(&shared.control);
                // The deadline of the slice, or of the patience.
                let patience = (!told).then_some(started + PATIENCE);
                let limit = due.into_iter().chain(patience).min();
                let idle = |c: &mut Control| !c.woken;
                let mut control = match limit {
                    Some(limit) => {
                        let left = limit.saturating_duration_since(Instant::now());
                        shared
                            .wake
                            .wait_timeout_while(control, left, idle)
                            .unwrap_or_else(|e| e.into_inner())
                            .0
                    }
                    None => shared
                        .wake
                        .wait_while(control, idle)
                        .unwrap_or_else(|e| e.into_inner()),
                };
                control.woken = false;
                if control.discard {
                    return Ok(false);
                }
                (stop, flush) = (control.stop, std::mem::take(&mut control.flush));
                cuts.retain(|c| c.1 != i64::MAX);
                cuts.append(&mut control.pauses);
                cuts.extend(control.paused.map(|since| (since, i64::MAX)));
            }
            let over = [&self.video, &self.audio]
                .into_iter()
                .flatten()
                .all(|r| !r.track().live());
            // (Read after the check: nothing more can come.)
            while let Some(Sample::Video(frame)) =
                self.video.as_ref().and_then(TrackReader::try_next)
            {
                if let Some(at) = recorded_time(&cuts, frame.timestamp_us) {
                    self.writer.video(&frame, at)?;
                }
            }
            while let Some(Sample::Audio(block)) =
                self.audio.as_ref().and_then(TrackReader::try_next)
            {
                if let Some(at) = recorded_time(&cuts, block.timestamp_us) {
                    self.writer.audio(&block, at)?;
                }
            }
            let last = stop || over;
            if last {
                let now = recorded_time(&cuts, now_us());
                self.writer.finish(now.or(cuts.last().map(|c| c.0)))?;
            }
            if !told {
                let waited = started.elapsed() >= PATIENCE;
                if self.writer.open(last || (waited && self.writer.any()))? || last {
                    told = true;
                    (self.event)(RecorderEvent::Started(self.writer.mime()));
                }
            }
            if last {
                if over && !stop {
                    (self.event)(RecorderEvent::TracksEnded);
                }
                let bytes = self.writer.complete();
                (self.event)(RecorderEvent::Data(bytes));
                return Ok(true);
            }
            if flush {
                if !std::mem::replace(&mut told, true) {
                    (self.event)(RecorderEvent::Started(self.writer.mime()));
                }
                let bytes = self.writer.take();
                (self.event)(RecorderEvent::Data(bytes));
            }
            if let (Some(at), Some(slice)) = (due, self.slice)
                && Instant::now() >= at
            {
                due = Some((at + slice).max(Instant::now()));
                let bytes = self.writer.take();
                if !bytes.is_empty() {
                    (self.event)(RecorderEvent::Data(bytes));
                }
            }
        }
    }
}

/// `at` with the pauses before it taken out; `None`: inside a pause.
fn recorded_time(cuts: &[(i64, i64)], at: i64) -> Option<i64> {
    let mut time = at;
    for &(from, to) in cuts {
        if (from..to).contains(&at) {
            return None;
        }
        if to <= at {
            time -= to - from;
        }
    }
    Some(time)
}

enum Sound {
    Aac(Box<AacEncoder>),
    Pcm,
}

/// Encodes samples and puts the file together.
struct Writer {
    format: Format,
    wants: (bool, bool),
    bitrates: (u32, u32),
    /// Track time of the file's beginning.
    origin: Option<i64>,
    video: Option<(H264Encoder, H264Config)>,
    video_track: Option<VideoTrack>,
    parameters: h264::Parameters,
    picture: Vec<u8>,
    sound: Option<(Sound, u16)>,
    /// Frames of sound encoded, from `sound_start` on.
    sound_start: i64,
    sound_frames: i64,
    /// AAC packets, or PCM frames, written.
    sound_written: i64,
    /// The last picture: its duration is known when the next one comes.
    held: Option<Frame>,
    frames: Vec<Frame>,
    end: i64,
    muxer: Option<Box<dyn Muxer>>,
    /// Everything goes out in one piece, header last.
    whole: bool,
    body: Vec<u8>,
    header_out: bool,
}

impl Writer {
    fn new(format: Format, options: &RecorderOptions) -> Writer {
        Writer {
            format,
            wants: (options.video.is_some(), options.audio.is_some()),
            bitrates: (options.video_bitrate, options.audio_bitrate),
            origin: None,
            video: None,
            video_track: None,
            parameters: h264::Parameters::default(),
            picture: Vec::new(),
            sound: None,
            sound_start: 0,
            sound_frames: 0,
            sound_written: 0,
            held: None,
            frames: Vec::new(),
            end: 0,
            muxer: None,
            whole: options.timeslice.is_none(),
            body: Vec::new(),
            header_out: false,
        }
    }

    /// Some sample arrived.
    fn any(&self) -> bool {
        self.origin.is_some()
    }

    fn mime(&self) -> String {
        let video = self.video_track.as_ref().map(|v| {
            // Matroska types name the codec only.
            match self.format.container {
                Container::Mp4 => v.parameters.codec(),
                Container::Matroska => "avc1".to_owned(),
            }
        });
        let video = video.or(self.wants.0.then(|| "avc1".to_owned()));
        self.format.actual(video.as_deref(), self.wants.1)
    }

    /// `at` on the file's clock.
    fn time(&mut self, at: i64) -> i64 {
        (at - *self.origin.get_or_insert(at)).max(0)
    }

    fn video(&mut self, frame: &VideoFrame, at: i64) -> Result<(), Error> {
        let at = self.time(at);
        if self.muxer.is_some() && self.video_track.is_none() {
            // The file was written without a video track.
            return Ok(());
        }
        let last = self.held.as_ref().map_or(-1, |f| f.time_us);
        if at <= last {
            return Ok(());
        }
        if self.video.is_none() {
            let (width, height) = coded_size(frame.width, frame.height);
            let config = H264Config {
                width,
                height,
                rate: RATE,
                bitrate: self.bitrates.0,
                gop: GOP,
                bt709: crate::yuv::default_bt709(height),
                profile: self.format.profile,
            };
            self.video = Some((H264Encoder::new(config)?, config));
        }
        let Some((encoder, config)) = &mut self.video else {
            return Ok(());
        };
        let size = (config.width, config.height);
        if (frame.width, frame.height) == size {
            crate::yuv::to_nv12(frame, config.bt709, &mut self.picture);
        } else {
            let scaled = frame.crop_and_scale(size.0, size.1);
            crate::yuv::to_nv12(&scaled, config.bt709, &mut self.picture);
        }
        let mut packets = Vec::new();
        encoder.encode(&self.picture, at, false, &mut packets)?;
        self.coded_video(packets);
        Ok(())
    }

    fn coded_video(&mut self, packets: Vec<Packet>) {
        for packet in packets {
            let data = h264::split(&packet.data, &mut self.parameters);
            if self.video_track.is_none()
                && let Some((_, config)) = &self.video
                && !self.parameters.pps.is_empty()
            {
                self.video_track = Some(VideoTrack {
                    width: config.width,
                    height: config.height,
                    parameters: self.parameters.clone(),
                });
            }
            let time_us = packet.timestamp_us;
            self.release_held(time_us);
            self.end = self.end.max(time_us);
            let long = |f: &Frame| {
                let age = time_us - f.time_us;
                age >= LONG_FRAGMENT_US || (packet.key && age >= FRAGMENT_US)
            };
            if self.frames.first().is_some_and(long) {
                self.write();
            }
            self.held = Some(Frame {
                video: true,
                key: packet.key,
                time_us,
                duration_us: 0,
                data,
            });
        }
    }

    /// The held picture lasts until `until`.
    fn release_held(&mut self, until: i64) {
        if let Some(mut frame) = self.held.take() {
            frame.duration_us = (until - frame.time_us).max(1);
            self.frames.push(frame);
        }
    }

    fn audio(&mut self, block: &AudioBlock, at: i64) -> Result<(), Error> {
        let at = self.time(at);
        if self.muxer.is_some() && self.sound.is_none() {
            return Ok(());
        }
        let channels = block.channels.clamp(1, 2);
        if self.sound.is_none() {
            self.open_sound(channels, at)?;
        }
        let Some((sound, coded)) = &mut self.sound else {
            return Ok(());
        };
        let expected = self.sound_start + frames_us(self.sound_frames);
        let gap = at - expected;
        let mut samples = Vec::new();
        if gap > GAP_US {
            let missing = gap * i64::from(AUDIO_RATE) / 1_000_000;
            samples.resize(missing as usize * usize::from(*coded), 0.0);
        }
        match (block.channels, *coded) {
            (1, 2) => samples.extend(block.samples.iter().flat_map(|&s| [s, s])),
            (2, 1) => samples.extend(block.samples.chunks_exact(2).map(|s| (s[0] + s[1]) / 2.0)),
            _ => samples.extend(&block.samples),
        }
        let count = samples.len() / usize::from(*coded);
        self.sound_frames += count as i64;
        self.end = self.end.max(self.sound_start + frames_us(self.sound_frames));
        match sound {
            Sound::Aac(encoder) => {
                let mut packets = Vec::new();
                encoder.encode(&samples, expected, &mut packets)?;
                self.coded_audio(packets);
            }
            Sound::Pcm => {
                let time_us = self.sound_start + frames_us(self.sound_written);
                self.sound_written += count as i64;
                self.frames.push(Frame {
                    video: false,
                    key: true,
                    time_us,
                    duration_us: frames_us(count as i64),
                    data: samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
                });
            }
        }
        // Without pictures nothing else ends a fragment.
        let old = self.frames.first().is_some_and(|f| self.end - f.time_us >= FRAGMENT_US);
        if !self.wants.0 && old {
            self.write();
        }
        Ok(())
    }

    fn open_sound(&mut self, channels: u16, at: i64) -> Result<(), Error> {
        let sound = if self.format.pcm {
            Sound::Pcm
        } else {
            Sound::Aac(Box::new(AacEncoder::new(channels, self.bitrates.1)?))
        };
        self.sound = Some((sound, channels));
        self.sound_start = at;
        Ok(())
    }

    fn coded_audio(&mut self, packets: Vec<Packet>) {
        const FRAME: i64 = AacEncoder::FRAME as i64;
        for packet in packets {
            let from = self.sound_start + frames_us(self.sound_written * FRAME);
            self.sound_written += 1;
            let to = self.sound_start + frames_us(self.sound_written * FRAME);
            self.frames.push(Frame {
                video: false,
                key: true,
                time_us: from,
                duration_us: to - from,
                data: packet.data,
            });
        }
    }

    /// No more samples; the last picture stays until `at` (track time).
    fn finish(&mut self, at: Option<i64>) -> Result<(), Error> {
        let mut packets = Vec::new();
        if let Some((encoder, _)) = &mut self.video {
            encoder.finish(&mut packets)?;
        }
        self.coded_video(std::mem::take(&mut packets));
        if let Some((Sound::Aac(encoder), _)) = &mut self.sound {
            encoder.finish(&mut packets)?;
        }
        self.coded_audio(packets);
        if let (Some(at), Some(origin)) = (at, self.origin) {
            self.end = self.end.max(at - origin);
        }
        if let Some(last) = &self.held {
            // At least a frame of the expected rate.
            let shortest = last.time_us + (1e6 / RATE) as i64;
            self.end = self.end.max(shortest);
            self.release_held(self.end);
        }
        Ok(())
    }

    /// Write the header once every track is known (`now`: with those that
    /// are). False: still waiting.
    fn open(&mut self, now: bool) -> Result<bool, Error> {
        if self.muxer.is_some() {
            return Ok(true);
        }
        let missing = |wanted: bool, there: bool| wanted && !there;
        let video = self.video_track.is_some();
        if missing(self.wants.0, video) || missing(self.wants.1, self.sound.is_some()) {
            if !now {
                return Ok(false);
            }
            // A picture has to be there; sound may still start.
            if self.wants.1 && self.sound.is_none() && self.any() {
                self.open_sound(2, 0)?;
            }
        }
        let audio = self.sound.as_ref().map(|(sound, channels)| AudioTrack {
            coding: match sound {
                Sound::Aac(encoder) => AudioCoding::Aac {
                    config: encoder.config.clone(),
                },
                Sound::Pcm => AudioCoding::Pcm,
            },
            channels: *channels,
        });
        if audio.is_none() && self.video_track.is_none() {
            return Ok(false);
        }
        let tracks = Tracks {
            video: self.video_track.clone(),
            audio,
        };
        self.muxer = Some(match self.format.container {
            Container::Mp4 => Box::new(mp4::Mp4::new(tracks)),
            Container::Matroska => Box::new(webm::Webm::new(tracks)),
        });
        Ok(true)
    }

    /// Append the collected frames to the file.
    fn write(&mut self) {
        if let Some(muxer) = &mut self.muxer {
            let frames = std::mem::take(&mut self.frames);
            self.body.extend(muxer.fragment(frames));
        }
    }

    /// What there is of the file; it goes on in pieces.
    fn take(&mut self) -> Vec<u8> {
        self.whole = false;
        self.write();
        let Some(muxer) = &self.muxer else {
            return Vec::new();
        };
        if self.body.is_empty() {
            return Vec::new();
        }
        let body = std::mem::take(&mut self.body);
        if std::mem::replace(&mut self.header_out, true) {
            return body;
        }
        let mut out = muxer.header(None);
        out.extend(body);
        out
    }

    /// The rest of the file.
    fn complete(&mut self) -> Vec<u8> {
        if !self.whole {
            return self.take();
        }
        self.write();
        let Some(muxer) = &self.muxer else {
            return Vec::new();
        };
        let mut out = muxer.header(Some(self.end));
        out.append(&mut self.body);
        out.extend(muxer.trailer());
        out
    }
}

/// Duration of `frames` audio frames.
fn frames_us(frames: i64) -> i64 {
    frames * 1_000_000 / i64::from(AUDIO_RATE)
}

/// The size a picture is encoded in: even, and within the encoder's limits.
fn coded_size(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let down = (f64::from(MAX_SIZE.0) / w).min(f64::from(MAX_SIZE.1) / h).min(1.0);
    let up = (f64::from(MIN_SIDE) / (w.min(h) * down)).max(1.0);
    let even = |v: f64, max: u32| ((v * down * up) as u32 & !1).clamp(MIN_SIDE, max);
    (even(w, MAX_SIZE.0), even(h, MAX_SIZE.1))
}

#[cfg(test)]
mod tests;
