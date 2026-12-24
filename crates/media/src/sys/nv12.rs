//! Shared input samples and output frames of the Media Foundation video
//! decoders: pick the decoder's NV12 (or P010) output type, read its coded
//! size, stride and display aperture, and bring 10 bits down to 8.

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
    /// The bytes of an 8-bit copy.
    narrow: Vec<u8>,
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
        match frame.data {
            FrameData::Decoder(locked) => self.reuse(locked),
            FrameData::Owned(data) => self.narrow = data,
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

    /// An NV12 copy of a P010 frame; its sample is free again.
    fn narrow(&mut self, locked: LockedFrame, geometry: &Geometry) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.narrow);
        out.clear();
        let row = geometry.width.next_multiple_of(2) as usize;
        let rows = geometry.height as usize + geometry.height.div_ceil(2) as usize;
        out.reserve_exact(row * rows);
        for line in locked.bytes().chunks(geometry.stride).take(rows) {
            narrow_row(&line[..row * 2], &mut out);
        }
        self.reuse(locked);
        out
    }
}

/// Ten bits in the upper ones of sixteen, rounded to eight.
fn narrow_row(line: &[u8], out: &mut Vec<u8>) {
    let samples = line.as_chunks::<2>().0;
    out.extend(
        samples
            .iter()
            .map(|s| (u16::from_le_bytes(*s).saturating_add(128) >> 8) as u8),
    );
}

/// The decoded frame in `sample`, one of `buffer`'s or the decoder's own.
pub fn read_frame(
    buffer: &mut OutputBuffer,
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
    let (stride, data) = if geometry.deep {
        let data = buffer.narrow(locked, geometry);
        (geometry.width.next_multiple_of(2) as usize, data.into())
    } else {
        (geometry.stride, FrameData::Decoder(locked))
    };
    Ok(Nv12Frame {
        width: geometry.width,
        height: geometry.height,
        stride,
        crop: geometry.crop,
        data,
        pts,
        dur,
    })
}

/// Threads of one decoder, enough for 1080p at 60 frames per second. By
/// default it starts one per core and waits for all of them, which takes
/// about twice as long on a busy machine.
const WORKERS: u32 = 4;

/// Have a decoder's threads share each frame instead of decoding several
/// ahead: 30 MB instead of 79 (H.264) and 122 instead of 246 (HEVC) at 1080p,
/// and still more than 60 frames per second.
pub fn limit_memory(transform: &IMFTransform) {
    // SAFETY: attribute writes on a valid transform.
    if let Ok(attributes) = unsafe { transform.GetAttributes() } {
        // An optimization: older decoders may refuse it.
        let _ = unsafe { attributes.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, WORKERS) };
        let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) };
    }
}

/// Pick an NV12 output type, or P010 if there is none, and read its geometry.
pub fn select_output(
    transform: &IMFTransform,
    label: &str,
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
        if subtype == MFVideoFormat_NV12 {
            chosen = Some(candidate);
            break;
        }
        if subtype == MFVideoFormat_P010 && chosen.is_none() {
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

    #[test]
    fn ten_bits_round_to_eight() {
        // 66 is half a step above: up.
        let line: Vec<u8> = [64u16, 65, 66, 1023]
            .iter()
            .flat_map(|v| (v << 6).to_le_bytes())
            .collect();
        let mut out = Vec::new();
        narrow_row(&line, &mut out);
        assert_eq!(out, [16, 16, 17, 255]);
    }

    /// A 4x2 P010 picture with a padded stride becomes tight NV12, in the
    /// memory of the frame before, and its sample is free again.
    #[test]
    fn a_deep_frame_becomes_nv12() {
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
        let row = |base: u16| -> Vec<u8> {
            let row = (0..5).map(|i| (base + i) << 8);
            row.flat_map(u16::to_le_bytes).collect()
        };
        let bytes = [row(10), row(20), row(30)].concat();
        let mut buffer = OutputBuffer::default();
        let sample = make_sample(&bytes, 0, 0).expect("sample");
        buffer.size = bytes.len() as u32;
        let frame = read_frame(&mut buffer, &sample, &geometry, 0.0, 0.0).expect("frame");
        assert_eq!(frame.stride, 4);
        assert_eq!(
            frame.data[..],
            [10, 11, 12, 13, 20, 21, 22, 23, 30, 31, 32, 33]
        );
        assert!(buffer.spare.is_some());
        let memory = frame.data.as_ptr();
        buffer.recycle(frame);
        let sample = make_sample(&bytes, 0, 0).expect("sample");
        let next = read_frame(&mut buffer, &sample, &geometry, 0.0, 0.0).expect("frame");
        assert_eq!(next.data.as_ptr(), memory);
    }
}
