//! WebCodecs contract: raw frames and sound as script handles them, and the
//! codec sessions of `lumen-media` behind `VideoDecoder`, `AudioDecoder`,
//! `VideoEncoder` and `AudioEncoder`.
//!
//! A [`CodecSession`] works through its [`CodecJob`]s in order on a thread of
//! its own and answers with [`CodecEvent`]s. Decoded frames that script has
//! not received yet hold a [`Slot`]; a decoder waits when it has too many out.

use std::sync::{Arc, Condvar, Mutex};

use crate::tracks::AudioBlock;

/// How the planes of a format share the colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    I420,
    I422,
    I444,
    Nv12,
    Rgba,
    Bgra,
}

/// A `VideoPixelFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameFormat {
    pub family: Family,
    /// A plane of its own, or the fourth byte (which means nothing without).
    pub alpha: bool,
    /// 8, 10 or 12; samples above 8 bits take two bytes, little endian.
    pub depth: u8,
}

/// One plane: `width >> across` samples of `bytes` bytes, `height >> down`
/// rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneShape {
    pub across: u32,
    pub down: u32,
    pub bytes: usize,
}

/// `length` samples in steps of `1 << shift`, the last one maybe in part.
fn shifted(length: u32, shift: u32) -> usize {
    length.div_ceil(1 << shift) as usize
}

impl PlaneShape {
    /// Bytes per row and rows of a picture part.
    pub fn size(&self, width: u32, height: u32) -> (usize, usize) {
        (
            shifted(width, self.across) * self.bytes,
            shifted(height, self.down),
        )
    }
}

impl FrameFormat {
    pub const fn new(family: Family) -> FrameFormat {
        FrameFormat {
            family,
            alpha: matches!(family, Family::Rgba | Family::Bgra),
            depth: 8,
        }
    }

    pub fn parse(name: &str) -> Option<FrameFormat> {
        let rgb = |family, alpha| {
            Some(FrameFormat {
                family,
                alpha,
                depth: 8,
            })
        };
        match name {
            "NV12" => return Some(FrameFormat::new(Family::Nv12)),
            "RGBA" => return rgb(Family::Rgba, true),
            "RGBX" => return rgb(Family::Rgba, false),
            "BGRA" => return rgb(Family::Bgra, true),
            "BGRX" => return rgb(Family::Bgra, false),
            _ => {}
        }
        let (family, rest) = [
            ("I420", Family::I420),
            ("I422", Family::I422),
            ("I444", Family::I444),
        ]
        .into_iter()
        .find_map(|(prefix, family)| Some((family, name.strip_prefix(prefix)?)))?;
        let (alpha, rest) = match rest.strip_prefix('A') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let depth = match rest {
            "" => 8,
            "P10" => 10,
            "P12" => 12,
            _ => return None,
        };
        Some(FrameFormat {
            family,
            alpha,
            depth,
        })
    }

    pub fn name(&self) -> String {
        let name = match (self.family, self.alpha) {
            (Family::Nv12, _) => "NV12",
            (Family::Rgba, true) => "RGBA",
            (Family::Rgba, false) => "RGBX",
            (Family::Bgra, true) => "BGRA",
            (Family::Bgra, false) => "BGRX",
            (Family::I420, false) => "I420",
            (Family::I422, false) => "I422",
            (Family::I444, false) => "I444",
            (Family::I420, true) => "I420A",
            (Family::I422, true) => "I422A",
            (Family::I444, true) => "I444A",
        };
        match self.depth {
            8 => name.to_owned(),
            depth => format!("{name}P{depth}"),
        }
    }

    pub fn is_rgb(&self) -> bool {
        matches!(self.family, Family::Rgba | Family::Bgra)
    }

    pub fn planes(&self) -> Vec<PlaneShape> {
        let bytes = 1 + usize::from(self.depth > 8);
        let plane = |across, down, bytes| PlaneShape {
            across,
            down,
            bytes,
        };
        let (across, down) = match self.family {
            Family::Rgba | Family::Bgra => return vec![plane(0, 0, 4)],
            Family::Nv12 => return vec![plane(0, 0, 1), plane(1, 1, 2)],
            Family::I420 => (1, 1),
            Family::I422 => (1, 0),
            Family::I444 => (0, 0),
        };
        let chroma = plane(across, down, bytes);
        let mut planes = vec![plane(0, 0, bytes), chroma, chroma];
        if self.alpha {
            planes.push(plane(0, 0, bytes));
        }
        planes
    }

    /// The planes of a picture one after the other without padding, and the
    /// bytes they take; `None`: more than memory can have.
    pub fn packed(&self, width: u32, height: u32) -> Option<(Vec<PlaneLayout>, usize)> {
        let mut layout = Vec::new();
        let mut offset = 0usize;
        for shape in self.planes() {
            let (stride, rows) = shape.size(width, height);
            layout.push(PlaneLayout { offset, stride });
            offset = offset.checked_add(stride.checked_mul(rows)?)?;
        }
        Some((layout, offset))
    }
}

/// Where a plane is in the bytes of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneLayout {
    pub offset: usize,
    pub stride: usize,
}

/// `[x, y, width, height]`, at samples of every plane.
pub type Part = [u32; 4];

/// The bytes behind a `VideoFrame`. Shared by its clones, never changed.
#[derive(Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub format: FrameFormat,
    /// The coded size.
    pub width: u32,
    pub height: u32,
    pub planes: Vec<PlaneLayout>,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for RawFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let format = self.format.name();
        write!(f, "RawFrame({format} {}x{})", self.width, self.height)
    }
}

impl RawFrame {
    /// `data` holds the planes at `planes`: `None` if it does not.
    pub fn new(
        format: FrameFormat,
        (width, height): (u32, u32),
        planes: Vec<PlaneLayout>,
        data: Vec<u8>,
    ) -> Option<RawFrame> {
        let shapes = format.planes();
        let fits = shapes.len() == planes.len()
            && shapes.iter().zip(&planes).all(|(shape, plane)| {
                let (row, rows) = shape.size(width, height);
                plane.stride >= row
                    && plane
                        .stride
                        .checked_mul(rows.saturating_sub(1))
                        .and_then(|before| before.checked_add(row)?.checked_add(plane.offset))
                        .is_some_and(|end| end <= data.len())
            });
        (fits && width > 0 && height > 0).then_some(RawFrame {
            format,
            width,
            height,
            planes,
            data,
        })
    }

    pub fn row(&self, plane: usize, row: usize) -> &[u8] {
        let PlaneLayout { offset, stride } = self.planes[plane];
        &self.data[offset + row * stride..]
    }

    /// Whether `part` lies in the picture.
    pub fn holds(&self, [x, y, width, height]: Part) -> bool {
        let within = |from: u32, length: u32, all| {
            from.checked_add(length).is_some_and(|end| end <= all) && length > 0
        };
        within(x, width, self.width) && within(y, height, self.height)
    }

    /// Copy `part` to the planes at `layout` in `out`. `false`: something
    /// does not fit.
    pub fn copy_part(&self, part: Part, layout: &[PlaneLayout], out: &mut [u8]) -> bool {
        let [x, y, width, height] = part;
        let shapes = self.format.planes();
        if !self.holds(part) || layout.len() != shapes.len() {
            return false;
        }
        for (plane, (shape, to)) in shapes.iter().zip(layout).enumerate() {
            let (row, rows) = shape.size(width, height);
            let left = (x >> shape.across) as usize * shape.bytes;
            let top = (y >> shape.down) as usize;
            for line in 0..rows {
                let start = line
                    .checked_mul(to.stride)
                    .and_then(|start| start.checked_add(to.offset));
                let Some(out) = start.and_then(|start| out.get_mut(start..)?.get_mut(..row)) else {
                    return false;
                };
                out.copy_from_slice(&self.row(plane, top + line)[left..][..row]);
            }
        }
        true
    }
}

/// Code points of ISO/IEC 23091-2, as far as they are stated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameColour {
    pub primaries: Option<u8>,
    pub transfer: Option<u8>,
    pub matrix: Option<u8>,
    pub full_range: Option<bool>,
}

impl FrameColour {
    /// Of videos that do not say.
    pub const VIDEO: FrameColour = FrameColour {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    };
}

/// An `AudioSampleFormat` without its arrangement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundFormat {
    U8,
    S16,
    S32,
    F32,
}

/// The samples behind an `AudioData`, native endian.
#[derive(Clone, Debug, PartialEq)]
pub struct RawSound {
    pub format: SoundFormat,
    /// One channel after the other instead of interleaved.
    pub planar: bool,
    pub rate: f32,
    pub channels: u32,
    pub frames: u32,
    pub data: Vec<u8>,
}

impl SoundFormat {
    pub fn bytes(self) -> usize {
        match self {
            SoundFormat::U8 => 1,
            SoundFormat::S16 => 2,
            SoundFormat::S32 | SoundFormat::F32 => 4,
        }
    }

    /// `u8-planar` and its like.
    pub fn parse(name: &str) -> Option<(SoundFormat, bool)> {
        let (name, planar) = match name.strip_suffix("-planar") {
            Some(name) => (name, true),
            None => (name, false),
        };
        let format = match name {
            "u8" => SoundFormat::U8,
            "s16" => SoundFormat::S16,
            "s32" => SoundFormat::S32,
            "f32" => SoundFormat::F32,
            _ => return None,
        };
        Some((format, planar))
    }

    pub fn name(self, planar: bool) -> String {
        let name = match self {
            SoundFormat::U8 => "u8",
            SoundFormat::S16 => "s16",
            SoundFormat::S32 => "s32",
            SoundFormat::F32 => "f32",
        };
        format!("{name}{}", if planar { "-planar" } else { "" })
    }

    fn read(self, bytes: &[u8]) -> f32 {
        match (self, bytes) {
            // (Both ends of the unsigned and signed ranges are full scale.)
            (SoundFormat::U8, &[v, ..]) => two_sided(f32::from(v) - 128.0, 128.0, 127.0),
            (SoundFormat::S16, &[a, b, ..]) => {
                two_sided(i16::from_ne_bytes([a, b]).into(), 32_768.0, 32_767.0)
            }
            (SoundFormat::S32, &[a, b, c, d, ..]) => {
                i32::from_ne_bytes([a, b, c, d]) as f32 / 2_147_483_648.0
            }
            (SoundFormat::F32, &[a, b, c, d, ..]) => f32::from_ne_bytes([a, b, c, d]),
            _ => 0.0,
        }
    }

    fn write(self, value: f32, out: &mut Vec<u8>) {
        let value = if value.is_nan() { 0.0 } else { value };
        match self {
            SoundFormat::U8 => {
                let scale = if value < 0.0 { 128.0 } else { 127.0 };
                out.push((value * scale + 128.0) as u8);
            }
            SoundFormat::S16 => {
                let scale = if value < 0.0 { 32_768.0 } else { 32_767.0 };
                // (`as` cuts off, like Chromium, and stays in range.)
                out.extend(((value * scale) as i16).to_ne_bytes());
            }
            SoundFormat::S32 => {
                out.extend(((f64::from(value) * 2_147_483_648.0) as i32).to_ne_bytes());
            }
            SoundFormat::F32 => out.extend(value.to_ne_bytes()),
        }
    }
}

fn two_sided(value: f32, low: f32, high: f32) -> f32 {
    value / if value < 0.0 { low } else { high }
}

impl RawSound {
    /// `None`: `data` has fewer samples than stated.
    pub fn new(
        (format, planar): (SoundFormat, bool),
        rate: f32,
        channels: u32,
        frames: u32,
        data: Vec<u8>,
    ) -> Option<RawSound> {
        let needed = (channels as usize)
            .checked_mul(frames as usize)?
            .checked_mul(format.bytes())?;
        (data.len() >= needed && channels > 0 && frames > 0).then_some(RawSound {
            format,
            planar,
            rate,
            channels,
            frames,
            data,
        })
    }

    fn sample(&self, channel: usize, frame: usize) -> &[u8] {
        let at = if self.planar {
            channel * self.frames as usize + frame
        } else {
            frame * self.channels as usize + channel
        };
        &self.data[at * self.format.bytes()..][..self.format.bytes()]
    }

    /// `count` frames from `first` on in another format: of channel `plane`,
    /// or of all of them interleaved. They have to exist.
    pub fn part(
        &self,
        (format, planar): (SoundFormat, bool),
        plane: u32,
        first: u32,
        count: u32,
    ) -> Vec<u8> {
        let all = 0..self.channels as usize;
        let channels = if planar {
            plane as usize..plane as usize + 1
        } else {
            all
        };
        let mut out = Vec::with_capacity(count as usize * channels.len() * format.bytes());
        for frame in first as usize..(first + count) as usize {
            for channel in channels.clone() {
                let sample = self.sample(channel, frame);
                match (self.format, format) {
                    (from, to) if from == to => out.extend_from_slice(sample),
                    (from, to) => to.write(from.read(sample), &mut out),
                }
            }
        }
        out
    }

    /// Everything as interleaved floats.
    pub fn interleaved(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.channels as usize * self.frames as usize);
        for frame in 0..self.frames as usize {
            for channel in 0..self.channels as usize {
                out.push(self.format.read(self.sample(channel, frame)));
            }
        }
        out
    }
}

/// `HardwarePreference`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hardware {
    #[default]
    Any,
    Prefer,
    Avoid,
}

/// What a codec is set up with; the members of the `…Config` dictionaries
/// that matter to it. Codec strings come as script wrote them.
#[derive(Clone, Debug, PartialEq)]
pub enum CodecConfig {
    VideoDecoder {
        codec: String,
        description: Option<Vec<u8>>,
        /// (0, 0): not stated.
        size: (u32, u32),
        hardware: Hardware,
    },
    AudioDecoder {
        codec: String,
        description: Option<Vec<u8>>,
        rate: u32,
        channels: u32,
    },
    VideoEncoder {
        codec: String,
        size: (u32, u32),
        bitrate: Option<u64>,
        framerate: Option<f64>,
        constant: bool,
        /// `bitrateMode: "quantizer"`.
        quantizer: bool,
        realtime: bool,
        hardware: Hardware,
        /// `alpha: "keep"`.
        alpha: bool,
        /// `scalabilityMode`.
        layers: Option<String>,
        /// `avc.format: "annexb"`.
        annexb: bool,
    },
    AudioEncoder {
        codec: String,
        rate: u32,
        channels: u32,
        bitrate: Option<u64>,
        constant: bool,
        opus: OpusSettings,
        /// `aac.format: "adts"`.
        adts: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusSettings {
    /// Microseconds.
    pub frame: u32,
    pub complexity: u32,
    /// `application`, 0: voip, 1: audio, 2: lowdelay.
    pub application: u8,
    pub fec: bool,
    pub dtx: bool,
    /// Expected, in percent.
    pub loss: u32,
}

impl Default for OpusSettings {
    fn default() -> OpusSettings {
        OpusSettings {
            frame: 20_000,
            complexity: 9,
            application: 1,
            fec: false,
            dtx: false,
            loss: 0,
        }
    }
}

/// A coded chunk. Times are in microseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub data: Vec<u8>,
    pub key: bool,
    pub timestamp: i64,
    pub duration: Option<i64>,
}

/// A picture with what a `VideoFrame` says about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub frame: Arc<RawFrame>,
    /// The visible part.
    pub part: Part,
    pub colour: FrameColour,
    pub timestamp: i64,
    pub duration: Option<i64>,
}

/// Work for a [`CodecSession`], done in order.
#[derive(Clone, Debug)]
pub enum CodecJob {
    /// Finish what came before, then go on with another configuration.
    Configure(Box<CodecConfig>),
    Decode(Chunk),
    EncodePicture {
        picture: Picture,
        /// As a key frame.
        key: bool,
    },
    EncodeSound {
        sound: Arc<RawSound>,
        timestamp: i64,
    },
    /// Give out everything, then [`CodecEvent::Flushed`].
    Flush(u32),
}

/// What a [`CodecSession`] reports, in order.
#[derive(Debug)]
pub enum CodecEvent {
    /// The next job left the queue.
    Taken,
    Picture(Picture, Slot),
    Sound {
        sound: Arc<RawSound>,
        timestamp: i64,
    },
    Chunk {
        chunk: Chunk,
        /// How to decode it, with the first one and after a change.
        config: Option<StreamConfig>,
        /// `svc.temporalLayerId`.
        layer: Option<u8>,
    },
    /// The jobs up to this flush are done. (0: a configuration works.)
    Flushed(u32),
    /// The end: the error's name and message.
    Failed(&'static str, String),
}

/// `EncodedVideoChunkMetadata.decoderConfig` and that of sound.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamConfig {
    pub description: Option<Vec<u8>>,
    pub colour: FrameColour,
}

/// Pictures on the way to script.
#[derive(Debug, Default)]
pub struct Slots {
    /// Taken ones, and whether nobody waits any more.
    state: Mutex<(usize, bool)>,
    freed: Condvar,
}

impl Slots {
    /// Take one of `most`; waits for it. `None`: closed.
    pub fn take(self: &Arc<Slots>, most: usize) -> Option<Slot> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = self
            .freed
            .wait_while(state, |(taken, closed)| *taken >= most && !*closed)
            .unwrap_or_else(|e| e.into_inner());
        if state.1 {
            return None;
        }
        state.0 += 1;
        Some(Slot(Arc::clone(self)))
    }

    /// Nobody waits from now on.
    pub fn close(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.freed.notify_all();
    }
}

/// One of the [`Slots`], until it is dropped.
#[derive(Debug)]
pub struct Slot(Arc<Slots>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).0 -= 1;
        self.0.freed.notify_one();
    }
}

/// A running codec. Dropping it ends the work; no event follows.
pub trait CodecSession {
    fn send(&self, job: CodecJob);
}

pub type CodecSink = Box<dyn Fn(CodecEvent) + Send>;

/// The codecs of `lumen-media`.
pub trait CodecService: Send + Sync {
    /// Whether a session of [`Self::open`] will work.
    fn supported(&self, config: &CodecConfig) -> bool;
    /// `Err`: the name and message of the error to report.
    fn open(&self, config: CodecConfig, sink: CodecSink) -> Box<dyn CodecSession>;
    /// Whether a chunk for this video codec starts a stream. The description
    /// says how its units are framed.
    fn is_key(&self, codec: &str, description: Option<&[u8]>, data: &[u8]) -> bool;
    /// Sound for a media stream track: 48 kHz, one or two channels.
    fn live_sound(&self, sound: &RawSound) -> AudioBlock;
    /// `part` in 8 bits as RGBA, not premultiplied, for an sRGB
    /// screen or as Display P3.
    fn rgba(&self, frame: &RawFrame, part: Part, colour: &FrameColour, p3: bool) -> Vec<u8>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_have_their_names_and_planes() {
        for name in [
            "I420", "I420P10", "I420P12", "I420A", "I420AP10", "I420AP12", "I422", "I422P10",
            "I422P12", "I422A", "I422AP10", "I422AP12", "I444", "I444P10", "I444P12", "I444A",
            "I444AP10", "I444AP12", "NV12", "RGBA", "RGBX", "BGRA", "BGRX",
        ] {
            let format = FrameFormat::parse(name).expect(name);
            assert_eq!(format.name(), name);
        }
        for name in ["", "i420", "NV12P10", "I420P8", "RGB", "I4201"] {
            assert_eq!(FrameFormat::parse(name), None, "{name}");
        }
        // Chromium's sizes for 5 × 3.
        for (name, size) in [("I420", 27), ("I422", 33), ("I444A", 60), ("I420AP10", 84)] {
            let format = FrameFormat::parse(name).unwrap();
            assert_eq!(format.packed(5, 3).unwrap().1, size, "{name}");
        }
    }

    #[test]
    fn parts_are_copied_with_any_layout() {
        let format = FrameFormat::new(Family::I420);
        let (planes, size) = format.packed(4, 4).unwrap();
        let data: Vec<u8> = (0..size as u8).collect();
        let frame = RawFrame::new(format, (4, 4), planes, data.clone()).unwrap();
        let (layout, size) = format.packed(2, 2).unwrap();
        let mut out = vec![0; size];
        assert!(frame.copy_part([2, 2, 2, 2], &layout, &mut out));
        assert_eq!(out, [10, 11, 14, 15, 19, 23]);
        assert!(!frame.copy_part([2, 2, 4, 2], &layout, &mut out));
        assert!(!frame.copy_part([2, 2, 2, 2], &layout, &mut out[..5]));
        // A frame with less data than its planes need is none.
        let (planes, _) = format.packed(4, 4).unwrap();
        assert!(RawFrame::new(format, (4, 4), planes, data[..23].to_vec()).is_none());
    }

    /// Values Chromium converts to.
    #[test]
    fn samples_change_their_format() {
        let f32s = |values: [f32; 4]| values.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let sound = RawSound::new(
            (SoundFormat::F32, false),
            48_000.0,
            2,
            2,
            f32s([-1.0, 0.0, 1.0, 0.25]),
        )
        .unwrap();
        assert_eq!(
            sound.part((SoundFormat::U8, false), 0, 0, 2),
            [0, 128, 255, 159]
        );
        let s16 =
            |values: &[i16]| -> Vec<u8> { values.iter().flat_map(|v| v.to_ne_bytes()).collect() };
        assert_eq!(
            sound.part((SoundFormat::S16, true), 1, 0, 2),
            s16(&[0, 8191])
        );
        assert_eq!(sound.part((SoundFormat::S16, true), 0, 1, 1), s16(&[32767]));
        let bytes = RawSound::new(
            (SoundFormat::U8, true),
            48_000.0,
            2,
            2,
            vec![0, 128, 255, 64],
        )
        .unwrap();
        assert_eq!(
            bytes.part((SoundFormat::F32, false), 0, 0, 2),
            f32s([-1.0, 1.0, 0.0, -0.5]) as Vec<u8>
        );
        assert!(RawSound::new((SoundFormat::F32, false), 1.0, 2, 2, vec![0; 15]).is_none());
    }

    #[test]
    fn a_closed_queue_lets_nobody_wait() {
        let slots = Arc::new(Slots::default());
        let first = slots.take(1).expect("a slot");
        let waiting = std::thread::spawn({
            let slots = Arc::clone(&slots);
            move || slots.take(1).is_some()
        });
        drop(first);
        assert!(waiting.join().unwrap());
        let _held = slots.take(1);
        slots.close();
        assert!(slots.take(1).is_none());
    }
}
