//! Shared input samples and output frames of the Media Foundation video
//! decoders: pick the decoder's NV12 (or P010) output type, read its coded
//! size, stride and display aperture.

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVDecNumWorkerThreads, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform,
    MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MFCreateMemoryBuffer, MFCreateSample, MFT_OUTPUT_STREAM_INFO,
    MFVideoFormat_NV12, MFVideoFormat_P010,
};

use crate::convert::{Crop, FrameData, Nv12Frame};

/// Largest coded frame accepted from a decoder (guards against absurd
/// streams; the 2:1 converter handles the rest).
pub const MAX_CODED_DIM: u32 = 8192;

#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    /// Bytes per row.
    pub stride: usize,
    pub crop: Crop,
    /// P010: 16 bits per sample, the upper ones used.
    pub deep: bool,
}

/// A decoded frame in the buffer the decoder wrote it to, locked for reading
/// until it is dropped.
pub struct LockedFrame {
    sample: IMFSample,
    buffer: IMFMediaBuffer,
    ptr: *const u8,
    len: usize,
}

// SAFETY: samples and memory buffers of Media Foundation are free-threaded
// (every thread that makes them is in the MTA), and only one thread at a time
// has the frame.
unsafe impl Send for LockedFrame {}

impl LockedFrame {
    fn new(sample: &IMFSample) -> Result<LockedFrame, Error> {
        // SAFETY: valid sample on this thread; `buffer` outlives `ptr`.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| Error::Decode(format!("ConvertToContiguousBuffer: {e}")))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut current = 0u32;
        // SAFETY: valid out-pointers; `drop` unlocks.
        unsafe { buffer.Lock(&mut ptr, None, Some(&mut current)) }
            .map_err(|e| Error::Decode(format!("media buffer lock: {e}")))?;
        let frame = LockedFrame {
            sample: sample.clone(),
            buffer,
            ptr,
            len: if ptr.is_null() { 0 } else { current as usize },
        };
        Ok(frame)
    }

    pub fn bytes(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the buffer promised `len` valid bytes at `ptr` while it is
        // locked, which it is as long as `self` lives; nobody writes to it.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for LockedFrame {
    fn drop(&mut self) {
        // SAFETY: matches the lock in `new`.
        let _ = unsafe { self.buffer.Unlock() };
    }
}

/// The samples a decoder writes its output to: a stream allocates nothing
/// once it runs, and copies no frame.
#[derive(Default)]
pub struct OutputBuffer {
    /// Of `size` bytes, empty.
    spare: Option<IMFSample>,
    size: u32,
}

impl OutputBuffer {
    /// The sample for the decoder's next output of up to `size` bytes.
    pub fn sample(&mut self, size: u32) -> Result<IMFSample, Error> {
        if self.size == size
            && let Some(sample) = self.spare.take()
        {
            return Ok(sample);
        }
        self.size = size;
        self.spare = None;
        let failed = |e| Error::Decode(format!("decoder output sample: {e}"));
        // SAFETY: Media Foundation buffer/sample creation on this thread.
        unsafe {
            let buffer = MFCreateMemoryBuffer(size).map_err(failed)?;
            let sample = MFCreateSample().map_err(failed)?;
            sample.AddBuffer(&buffer).map_err(failed)?;
            Ok(sample)
        }
    }

    /// Nothing was written to `sample`.
    pub fn unused(&mut self, sample: Option<IMFSample>) {
        self.spare = sample;
    }

    /// The caller is done with `frame`.
    pub fn recycle(&mut self, frame: Nv12Frame) {
        if let FrameData::Decoder(locked) = frame.data {
            self.reuse(locked);
        }
    }

    fn reuse(&mut self, locked: LockedFrame) {
        let sample = locked.sample.clone();
        drop(locked);
        // As empty as a new one.
        // SAFETY: valid sample and buffer on this thread, unlocked.
        let reset = unsafe {
            sample.GetBufferByIndex(0).and_then(|buffer| {
                let whole = buffer.GetMaxLength()? == self.size;
                buffer.SetCurrentLength(0)?;
                Ok(whole)
            })
        };
        if reset.is_ok_and(|whole| whole) {
            self.spare = Some(sample);
        }
    }
}

/// The decoded frame in `sample`.
pub fn read_frame(
    sample: &IMFSample,
    geometry: &Geometry,
    pts: f64,
    dur: f64,
) -> Result<Nv12Frame, Error> {
    let locked = LockedFrame::new(sample)?;
    let rows = geometry.height as usize + geometry.height.div_ceil(2) as usize;
    let needed = geometry.stride * rows;
    if locked.len < needed {
        return Err(Error::Decode(format!(
            "short frame: {} < {needed}",
            locked.len
        )));
    }
    Ok(Nv12Frame {
        width: geometry.width,
        height: geometry.height,
        stride: geometry.stride,
        crop: geometry.crop,
        deep: geometry.deep,
        data: FrameData::Decoder(locked),
        pts,
        dur,
        reduced: None,
        alpha: None,
    })
}

/// Threads of one decoder for pictures of so many pixels: four are enough for
/// 1080p at 60 frames per second. By default it starts one per core and waits
/// for all of them, which takes about twice as long on a busy machine. Small
/// pictures need no company: waiting for each other takes four threads half
/// again the time one needs for all.
fn workers(pixels: u64) -> u32 {
    if (1..=1280 * 1024).contains(&pixels) {
        1
    } else {
        4
    }
}

/// The same for one that has to go through many pictures at once: each thread
/// has one of its own, so more of them help.
fn hasty_workers() -> u32 {
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8) as u32)
}

/// Have a decoder's threads share each frame instead of decoding several
/// ahead: 30 MB instead of 79 (H.264) and 122 instead of 246 (HEVC) at 1080p,
/// and still more than 60 frames per second. `pixels`: of a picture, 0 if
/// that is not known. `hasty`: several ahead after all, which is three to four
/// times as fast and comes at the price of more memory.
pub fn set_threads(transform: &IMFTransform, pixels: u64, hasty: bool) {
    let workers = match hasty {
        true => hasty_workers(),
        false => workers(pixels),
    };
    // SAFETY: attribute writes on a valid transform.
    if let Ok(attributes) = unsafe { transform.GetAttributes() } {
        // An optimization: older decoders may refuse it.
        let _ = unsafe { attributes.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, workers) };
        let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, u32::from(!hasty)) };
    }
}

/// Pick an NV12 output type, or P010 for `deep` pictures, else the other of
/// the two, and read its geometry.
pub fn select_output(
    transform: &IMFTransform,
    label: &str,
    deep: bool,
) -> Result<(Geometry, MFT_OUTPUT_STREAM_INFO), Error> {
    let mut chosen = None;
    for index in 0..8u32 {
        let Ok(candidate) = (unsafe { transform.GetOutputAvailableType(0, index) }) else {
            break;
        };
        // SAFETY: attribute read on a valid media type.
        let Ok(subtype) = (unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        let (best, other) = if deep {
            (MFVideoFormat_P010, MFVideoFormat_NV12)
        } else {
            (MFVideoFormat_NV12, MFVideoFormat_P010)
        };
        if subtype == best {
            chosen = Some(candidate);
            break;
        }
        if subtype == other && chosen.is_none() {
            chosen = Some(candidate);
        }
    }
    let output = chosen
        .ok_or_else(|| Error::Decode(format!("{label} decoder offers no usable output type")))?;
    // SAFETY: setting the output type to one the MFT just advertised.
    unsafe { transform.SetOutputType(0, &output, 0) }
        .map_err(|e| Error::Decode(format!("{label} SetOutputType: {e}")))?;
    let geometry = geometry_of(&output)?;
    // SAFETY: valid transform.
    let info = unsafe { transform.GetOutputStreamInfo(0) }
        .map_err(|e| Error::Decode(format!("GetOutputStreamInfo: {e}")))?;
    Ok((geometry, info))
}

pub fn geometry_of(output: &IMFMediaType) -> Result<Geometry, Error> {
    // SAFETY: attribute reads; missing attributes fall back below.
    let packed = unsafe { output.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
    let width = (packed >> 32) as u32;
    let height = packed as u32;
    if width == 0 || height == 0 || width > MAX_CODED_DIM || height > MAX_CODED_DIM {
        return Err(Error::Decode(format!(
            "unusable frame size {width}x{height}"
        )));
    }
    let deep =
        unsafe { output.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|format| format == MFVideoFormat_P010);
    let row = width.next_multiple_of(2) as usize * if deep { 2 } else { 1 };
    let stride = unsafe { output.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map_or(0, |s| (s as i32).unsigned_abs() as usize)
        .max(row);

    let mut crop = Crop {
        x: 0,
        y: 0,
        width,
        height,
    };
    // SAFETY: blob read into a fixed buffer; MFVideoArea is 16 bytes.
    let mut area = [0u8; 16];
    let mut size = 0u32;
    if unsafe { output.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, Some(&mut size)) }
        .is_ok()
        && size >= 16
    {
        let x = i16::from_le_bytes([area[2], area[3]]);
        let y = i16::from_le_bytes([area[6], area[7]]);
        let cx = i32::from_le_bytes([area[8], area[9], area[10], area[11]]);
        let cy = i32::from_le_bytes([area[12], area[13], area[14], area[15]]);
        if x >= 0 && y >= 0 && cx > 0 && cy > 0 {
            let x = (x as u32).min(width - 1);
            let y = (y as u32).min(height - 1);
            let cx = (cx as u32).min(width - x);
            let cy = (cy as u32).min(height - y);
            // NV12 chroma is subsampled 2x2; keep the crop even-aligned.
            crop = Crop {
                x: x & !1,
                y: y & !1,
                width: (cx & !1).max(2),
                height: (cy & !1).max(2),
            };
        }
    }
    // 1088-row coded frames crop to 1080 even without an aperture.
    if crop.height > 1080 && crop.height % 16 == 8 && crop.height - 8 == 1080 {
        crop.height = 1080;
    }
    Ok(Geometry {
        width,
        height,
        stride,
        crop,
        deep,
    })
}

/// A decoder's input sample.
pub fn make_sample(data: &[u8], pts: i64, dur: i64) -> Result<IMFSample, Error> {
    debug_assert!(!data.is_empty());
    // SAFETY: Media Foundation buffer/sample creation on this thread.
    let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
        .map_err(|e| Error::Decode(format!("MFCreateMemoryBuffer: {e}")))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut max = 0u32;
    // SAFETY: valid out-pointers; unlock below always runs.
    unsafe { buffer.Lock(&mut ptr, Some(&mut max), None) }
        .map_err(|e| Error::Decode(format!("media buffer lock: {e}")))?;
    if ptr.is_null() || max < data.len() as u32 {
        let _ = unsafe { buffer.Unlock() };
        return Err(Error::Decode("decoder input buffer too small".to_owned()));
    }
    // SAFETY: `max` bytes are writable at `ptr`.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
    let _ = unsafe { buffer.Unlock() };
    // SAFETY: length within the buffer.
    unsafe { buffer.SetCurrentLength(data.len() as u32) }
        .map_err(|e| Error::Decode(format!("SetCurrentLength: {e}")))?;
    let sample =
        unsafe { MFCreateSample() }.map_err(|e| Error::Decode(format!("MFCreateSample: {e}")))?;
    // SAFETY: both interfaces valid.
    unsafe {
        sample
            .AddBuffer(&buffer)
            .map_err(|e| Error::Decode(format!("AddBuffer: {e}")))?;
        sample
            .SetSampleTime(pts)
            .map_err(|e| Error::Decode(format!("SetSampleTime: {e}")))?;
        if dur > 0 {
            let _ = sample.SetSampleDuration(dur);
        }
    }
    Ok(sample)
}

pub fn seconds_to_100ns(seconds: f64) -> i64 {
    (seconds.max(0.0) * 10_000_000.0) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 P010 picture with a padded stride is read where it is, and its
    /// sample is free again after that.
    #[test]
    fn a_deep_frame_is_not_copied() {
        let geometry = Geometry {
            width: 4,
            height: 2,
            stride: 10,
            crop: Crop {
                x: 0,
                y: 0,
                width: 4,
                height: 2,
            },
            deep: true,
        };
        let bytes: Vec<u8> = (0..30).collect();
        let mut buffer = OutputBuffer::default();
        let sample = make_sample(&bytes, 0, 0).expect("sample");
        buffer.size = bytes.len() as u32;
        let frame = read_frame(&sample, &geometry, 0.0, 0.0).expect("frame");
        assert!(frame.deep && frame.stride == 10);
        assert_eq!(frame.data[..], bytes);
        assert!(buffer.spare.is_none());
        buffer.recycle(frame);
        assert!(buffer.spare.is_some());
    }
}
