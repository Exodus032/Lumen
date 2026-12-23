//! Shared NV12 output geometry for Media Foundation video decoders (H.264,
//! VP8/VP9): pick the decoder's NV12 output type and read its coded size,
//! stride and display aperture.

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MFCreateMemoryBuffer, MFCreateSample, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MFT_OUTPUT_STREAM_INFO, MFVideoFormat_NV12,
};

use crate::convert::{Crop, Nv12Frame};

/// Largest coded frame accepted from a decoder (guards against absurd
/// streams; the 2:1 converter handles the rest).
pub const MAX_CODED_DIM: u32 = 8192;

#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub crop: Crop,
}

/// Where a decoder writes its output, and frame memory for reuse: a stream
/// allocates nothing once it runs.
#[derive(Default)]
pub struct OutputBuffer {
    sample: Option<(u32, IMFSample, IMFMediaBuffer)>,
    spare: Vec<Vec<u8>>,
}

impl OutputBuffer {
    /// Frames kept for reuse.
    const SPARE: usize = 1;

    /// The sample for the decoder's next output of up to `size` bytes.
    pub fn sample(&mut self, size: u32) -> Result<IMFSample, Error> {
        let failed = |e| Error::Decode(format!("decoder output sample: {e}"));
        if let Some((have, sample, buffer)) = &self.sample
            && *have == size
        {
            // An empty one, as when new.
            // SAFETY: valid buffer on this thread.
            unsafe { buffer.SetCurrentLength(0) }.map_err(failed)?;
            return Ok(sample.clone());
        }
        // SAFETY: Media Foundation buffer/sample creation on this thread.
        let (sample, buffer) = unsafe {
            let buffer = MFCreateMemoryBuffer(size).map_err(failed)?;
            let sample = MFCreateSample().map_err(failed)?;
            sample.AddBuffer(&buffer).map_err(failed)?;
            (sample, buffer)
        };
        self.sample = Some((size, sample.clone(), buffer));
        Ok(sample)
    }

    pub fn recycle(&mut self, frame: Nv12Frame) {
        if self.spare.len() < Self::SPARE {
            self.spare.push(frame.data);
        }
    }

    /// Copy a decoded frame out of `sample`.
    pub fn read(
        &mut self,
        sample: &IMFSample,
        geometry: &Geometry,
        pts: f64,
        dur: f64,
    ) -> Result<Nv12Frame, Error> {
        // SAFETY: COM buffer access; the slice lives only inside the lock.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| Error::Decode(format!("ConvertToContiguousBuffer: {e}")))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max = 0u32;
        let mut current = 0u32;
        // SAFETY: valid out-pointers; `Unlock` below is always reached.
        unsafe { buffer.Lock(&mut ptr, Some(&mut max), Some(&mut current)) }
            .map_err(|e| Error::Decode(format!("media buffer lock: {e}")))?;
        if ptr.is_null() {
            let _ = unsafe { buffer.Unlock() };
            return Err(Error::Decode("media buffer has no data".to_owned()));
        }
        let needed = geometry.stride * geometry.height as usize * 3 / 2;
        let len = (current as usize).min(needed);
        let mut data = self.spare.pop().unwrap_or_default();
        data.clear();
        // SAFETY: the MFT promises `current` valid bytes at `ptr`.
        data.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
        // SAFETY: matches the successful `Lock`.
        let _ = unsafe { buffer.Unlock() };
        if data.len() < needed {
            return Err(Error::Decode(format!(
                "short NV12 frame: {} < {needed}",
                data.len()
            )));
        }
        Ok(Nv12Frame {
            width: geometry.width,
            height: geometry.height,
            stride: geometry.stride,
            crop: geometry.crop,
            data,
            pts,
            dur,
        })
    }
}

/// Pick an NV12 output type and read its geometry.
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
    }
    let output = chosen
        .ok_or_else(|| Error::Decode(format!("{label} decoder offers no NV12 output type")))?;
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
    let stride = unsafe { output.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|s| (s as i32).unsigned_abs() as usize)
        .unwrap_or(width as usize);
    let stride = stride.max(width as usize);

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
    })
}
