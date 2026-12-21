//! VP8/VP9 decoder wrapper around Media Foundation's store VP9 decoder MFT
//! (the "VP9 Video Extensions" package's `VP9VideoExtensionDecoder`).
//!
//! The decoder is located through `MFTEnumEx` (its CLSID is not part of the
//! SDK) and instantiated per player thread, like the H.264 MFT. It decodes
//! both VP8 and VP9 — verified by feeding both IVF varieties — and outputs
//! NV12.

use std::mem::ManuallyDrop;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_NV12, MFVideoFormat_VP80, MFVideoFormat_VP90, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::CoTaskMemFree;

use super::com::ComGuard;
use super::nv12::{Geometry, select_output};
use crate::convert::Nv12Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VpxKind {
    Vp8,
    Vp9,
}

impl VpxKind {
    fn subtype(self) -> windows::core::GUID {
        match self {
            VpxKind::Vp8 => MFVideoFormat_VP80,
            VpxKind::Vp9 => MFVideoFormat_VP90,
        }
    }

    fn label(self) -> &'static str {
        match self {
            VpxKind::Vp8 => "VP8",
            VpxKind::Vp9 => "VP9",
        }
    }
}

/// Whether a VP8/VP9 decoder MFT is installed (used by the MIME checks).
pub fn available() -> bool {
    has_decoder(MFVideoFormat_VP90)
}

fn has_decoder(subtype: windows::core::GUID) -> bool {
    enumerate(subtype).map(|list| list > 0).unwrap_or(false)
}

/// Enumerate decoders for `subtype`; returns the count and releases the
/// activate array.
fn enumerate(subtype: windows::core::GUID) -> Result<u32, Error> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid out-pointers; the array is one CoTaskMemAlloc block.
    let result = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_ALL,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
    };
    if !list.is_null() {
        // SAFETY: allocated by MFTEnumEx.
        unsafe { CoTaskMemFree(Some(list.cast())) };
    }
    result.map_err(|e| Error::Decode(format!("VPx decoder enumeration: {e}")))?;
    Ok(count)
}

fn find_decoder(subtype: windows::core::GUID) -> Result<IMFTransform, Error> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: out-pointers are valid; the returned array is one allocation
    // freed with `CoTaskMemFree` right after the first activate is read.
    let result = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_ALL,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
    };
    let mut activate = None;
    if result.is_ok() && !list.is_null() && count > 0 {
        // SAFETY: `list` holds `count` valid activate pointers.
        activate = unsafe { std::ptr::read(list) };
    }
    if !list.is_null() {
        // SAFETY: allocated by MFTEnumEx.
        unsafe { CoTaskMemFree(Some(list.cast())) };
    }
    let activate = activate.ok_or_else(|| {
        Error::Decode("no VP8/VP9 decoder MFT is installed on this system".to_owned())
    })?;
    // SAFETY: activate object on this MTA thread.
    unsafe { activate.ActivateObject::<IMFTransform>() }
        .map_err(|e| Error::Decode(format!("VPx decoder MFT: {e}")))
}

/// One VP8/VP9 decoder. Create it on the thread that will use it (COM MTA).
pub struct VpxDecoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    geometry: Geometry,
    #[allow(dead_code)]
    kind: VpxKind,
    pending: Option<IMFSample>,
    started: bool,
    drained: bool,
    _com: ComGuard,
}

impl VpxDecoder {
    pub fn new(kind: VpxKind, width: u32, height: u32) -> Result<VpxDecoder, Error> {
        let com = ComGuard::new();
        let width = width.max(2) & !1;
        let height = height.max(2) & !1;
        let transform = find_decoder(kind.subtype())?;
        let input = unsafe { MFCreateMediaType() }
            .map_err(|e| Error::Decode(format!("MFCreateMediaType: {e}")))?;
        // SAFETY: plain attribute writes on a valid media type.
        unsafe {
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| Error::Decode(format!("{} input type: {e}", kind.label())))?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &kind.subtype())
                .map_err(|e| Error::Decode(format!("{} input type: {e}", kind.label())))?;
            input
                .SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)
                .map_err(|e| Error::Decode(format!("{} frame size: {e}", kind.label())))?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| Error::Decode(format!("{} interlace: {e}", kind.label())))?;
            transform
                .SetInputType(0, &input, 0)
                .map_err(|e| Error::Decode(format!("{} SetInputType: {e}", kind.label())))?;
        }
        // Unlike the H.264 MFT this decoder refuses input until an output
        // type has been selected, so negotiate it eagerly.
        let (geometry, info) = select_output(&transform, kind.label())?;
        let mut decoder = VpxDecoder {
            transform,
            info,
            geometry,
            kind,
            pending: None,
            started: false,
            drained: false,
            _com: com,
        };
        decoder.begin_streaming()?;
        Ok(decoder)
    }

    fn begin_streaming(&mut self) -> Result<(), Error> {
        if !self.started {
            // SAFETY: MFT messages with no pointer payload. (A COMMAND_FLUSH
            // here would drop the output type negotiated in `new`, leaving the
            // decoder unable to produce frames.)
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(|e| {
                        Error::Decode(format!("{} begin streaming: {e}", self.kind.label()))
                    })?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                    .map_err(|e| {
                        Error::Decode(format!("{} start of stream: {e}", self.kind.label()))
                    })?;
            }
            self.started = true;
        }
        Ok(())
    }

    /// Feed one coded frame (raw VP8/VP9 frame, no container framing).
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, _keyframe: bool) -> Result<(), Error> {
        self.begin_streaming()?;
        self.drained = false;
        let sample = make_sample(data, seconds_to_100ns(pts), seconds_to_100ns(dur))?;
        if let Some(previous) = self.pending.take() {
            self.submit(previous)?;
        }
        self.submit(sample)
    }

    fn submit(&mut self, sample: IMFSample) -> Result<(), Error> {
        // SAFETY: sample is used only on this thread; zero-length input never
        // reaches here.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.pending = Some(sample);
                Ok(())
            }
            Err(e) => Err(Error::Decode(format!(
                "{} ProcessInput: {e}",
                self.kind.label()
            ))),
        }
    }

    fn retry_pending(&mut self) {
        if let Some(sample) = self.pending.take() {
            // SAFETY: as in `submit`; on failure keep the sample.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => self.pending = Some(sample),
                Err(_) => {}
            }
        }
    }

    /// Pull one decoded frame, if available.
    pub fn pull(&mut self) -> Result<Option<Nv12Frame>, Error> {
        self.retry_pending();
        let provides = self.info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let ours = if provides {
            None
        } else {
            let size = self
                .info
                .cbSize
                .max(self.geometry.stride as u32 * self.geometry.height * 3 / 2);
            let buffer = unsafe { MFCreateMemoryBuffer(size) }
                .map_err(|e| Error::Decode(format!("MFCreateMemoryBuffer: {e}")))?;
            let sample = unsafe { MFCreateSample() }
                .map_err(|e| Error::Decode(format!("MFCreateSample: {e}")))?;
            unsafe {
                sample
                    .AddBuffer(&buffer)
                    .map_err(|e| Error::Decode(format!("AddBuffer: {e}")))?;
            }
            Some(sample)
        };
        let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(ours.clone()),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: one output buffer for stream 0; the MFT writes the produced
        // sample or leaves ours in place.
        let result = unsafe { self.transform.ProcessOutput(0, &mut outputs, &mut status) };
        let produced = unsafe { ManuallyDrop::take(&mut outputs[0].pSample) };
        let _events = unsafe { ManuallyDrop::take(&mut outputs[0].pEvents) };
        match result {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e)
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                    || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
            {
                let (geometry, info) = select_output(&self.transform, self.kind.label())?;
                self.geometry = geometry;
                self.info = info;
                return Ok(None);
            }
            Err(e) => {
                return Err(Error::Decode(format!(
                    "{} ProcessOutput: {e}",
                    self.kind.label()
                )));
            }
        }
        let Some(sample) = produced else {
            return Ok(None);
        };
        // SAFETY: valid sample on this thread.
        let pts = unsafe { sample.GetSampleTime() }
            .map(|t| t as f64 / 10_000_000.0)
            .unwrap_or(0.0);
        let dur = unsafe { sample.GetSampleDuration() }
            .map(|t| t as f64 / 10_000_000.0)
            .unwrap_or(0.0);
        self.read_frame(&sample, pts, dur).map(Some)
    }

    fn read_frame(&self, sample: &IMFSample, pts: f64, dur: f64) -> Result<Nv12Frame, Error> {
        // SAFETY: COM buffer access; the copy happens under the lock.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| Error::Decode(format!("ConvertToContiguousBuffer: {e}")))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max = 0u32;
        let mut current = 0u32;
        // SAFETY: valid out-pointers; `Unlock` below always runs.
        unsafe { buffer.Lock(&mut ptr, Some(&mut max), Some(&mut current)) }
            .map_err(|e| Error::Decode(format!("media buffer lock: {e}")))?;
        if ptr.is_null() {
            let _ = unsafe { buffer.Unlock() };
            return Err(Error::Decode("media buffer has no data".to_owned()));
        }
        let needed = self.geometry.stride * self.geometry.height as usize * 3 / 2;
        let len = (current as usize).min(needed);
        // SAFETY: the MFT promises `current` valid bytes at `ptr`.
        let data = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
        // SAFETY: matches the successful `Lock`.
        let _ = unsafe { buffer.Unlock() };
        if data.len() < needed {
            return Err(Error::Decode(format!(
                "short NV12 frame: {} < {needed}",
                data.len()
            )));
        }
        Ok(Nv12Frame {
            width: self.geometry.width,
            height: self.geometry.height,
            stride: self.geometry.stride,
            crop: self.geometry.crop,
            data,
            pts,
            dur,
        })
    }

    /// Signal end of stream; the caller drains with [`Self::pull`] until `None`.
    pub fn signal_eos(&mut self) -> Result<(), Error> {
        if self.drained {
            return Ok(());
        }
        self.drained = true;
        self.retry_pending();
        // SAFETY: MFT messages without pointer payloads.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
        }
        .map_err(|e| Error::Decode(format!("{} end of stream: {e}", self.kind.label())))?;
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| Error::Decode(format!("{} drain: {e}", self.kind.label())))?;
        Ok(())
    }

    pub fn is_drained(&self) -> bool {
        self.drained
    }

    /// Flush after a seek.
    pub fn flush(&mut self) {
        self.pending = None;
        self.drained = false;
        // SAFETY: MFT message without pointer payload. Restart streaming (and
        // re-select the output type, which the flush may have cleared).
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        self.started = false;
        if select_output(&self.transform, self.kind.label()).is_ok() {
            let (geometry, info) = select_output(&self.transform, self.kind.label())
                .unwrap_or((self.geometry, self.info));
            self.geometry = geometry;
            self.info = info;
        }
        let _ = self.begin_streaming();
    }
}

fn make_sample(data: &[u8], pts: i64, dur: i64) -> Result<IMFSample, Error> {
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

fn seconds_to_100ns(seconds: f64) -> i64 {
    (seconds.max(0.0) * 10_000_000.0) as i64
}
