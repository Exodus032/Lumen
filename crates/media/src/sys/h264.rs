//! H.264 decoder wrapper around the Media Foundation decoder MFT.

use std::mem::ManuallyDrop;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    CMSH264DecoderMFT, CODECAPI_AVDecNumWorkerThreads, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::GUID;

use super::com::ComGuard;
use super::nv12::{Geometry, select_output};
use crate::convert::{Crop, Nv12Frame};

/// Threads of one decoder, enough for 1080p at 60 frames per second. By
/// default it starts one per core and waits for all of them, which takes
/// about twice as long on a busy machine.
const WORKERS: u32 = 4;

/// One H.264 decoder. Create it on the thread that will use it (COM MTA).
pub struct H264Decoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    geometry: Geometry,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    nal_len: u8,
    /// Input the MFT rejected with `MF_E_NOTACCEPTING`.
    pending: Option<IMFSample>,
    started: bool,
    drained: bool,
    _com: ComGuard,
}

impl H264Decoder {
    pub fn new(sps: &[Vec<u8>], pps: &[Vec<u8>], nal_len: u8) -> Result<H264Decoder, Error> {
        let com = ComGuard::new();
        // SAFETY: COM factory call with a static CLSID; the MFT is used only
        // on this thread.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| Error::Decode(format!("H.264 decoder MFT: {e}")))?;

        // SAFETY: attribute write on a valid transform.
        if let Ok(attributes) = unsafe { transform.GetAttributes() } {
            // An optimization: older decoders may refuse it.
            let _ = unsafe { attributes.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, WORKERS) };
        }

        let input = unsafe { MFCreateMediaType() }
            .map_err(|e| Error::Decode(format!("MFCreateMediaType: {e}")))?;
        set_guid(&input, &MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        set_guid(&input, &MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        // The decoder learns the stream dimensions from the SPS/PPS; without
        // them it advertises a 1920x1080 placeholder output type.
        let mut sequence = Vec::with_capacity(64);
        for nal in sps.iter().chain(pps.iter()) {
            sequence.extend_from_slice(&[0, 0, 0, 1]);
            sequence.extend_from_slice(nal);
        }
        // SAFETY: plain attribute writes on a valid media type.
        unsafe {
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| Error::Decode(format!("H.264 input type: {e}")))?;
            if !sequence.is_empty() {
                input
                    .SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &sequence)
                    .map_err(|e| Error::Decode(format!("H.264 sequence header: {e}")))?;
            }
            transform
                .SetInputType(0, &input, 0)
                .map_err(|e| Error::Decode(format!("H.264 SetInputType: {e}")))?;
        }

        // Do not configure an output type yet: the decoder renegotiates to
        // the real frame size after the first input (a placeholder type makes
        // it swallow the first GOP). Ask for a generous provisional buffer.
        let info = unsafe { transform.GetOutputStreamInfo(0) }.unwrap_or(MFT_OUTPUT_STREAM_INFO {
            dwFlags: 0,
            cbSize: 8 << 20,
            cbAlignment: 0,
        });
        let geometry = Geometry {
            width: 0,
            height: 0,
            stride: 0,
            crop: Crop::default(),
        };
        let mut decoder = H264Decoder {
            transform,
            info,
            geometry,
            sps: sps.to_vec(),
            pps: pps.to_vec(),
            nal_len: nal_len.clamp(1, 4),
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
            // SAFETY: MFT messages with no pointer payload (the sequence the
            // decoder documents: flush, begin streaming, start of stream).
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(|e| Error::Decode(format!("H.264 begin streaming: {e}")))?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                    .map_err(|e| Error::Decode(format!("H.264 start of stream: {e}")))?;
            }
            self.started = true;
        }
        Ok(())
    }

    /// Feed one coded frame (length-prefixed NAL units as stored in MP4).
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        self.begin_streaming()?;
        self.drained = false;
        let annexb = self.to_annexb(data, keyframe);
        let sample = make_sample(&annexb, seconds_to_100ns(pts), seconds_to_100ns(dur))?;
        if let Some(previous) = self.pending.take() {
            self.submit(previous)?;
        }
        self.submit(sample)
    }

    fn submit(&mut self, sample: IMFSample) -> Result<(), Error> {
        // SAFETY: sample belongs to this MFT's thread; zero-length input is
        // rejected by the MFT and never produced here.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.pending = Some(sample);
                Ok(())
            }
            Err(e) => Err(Error::Decode(format!("H.264 ProcessInput: {e}"))),
        }
    }

    /// Try to submit an input the MFT previously refused.
    fn retry_pending(&mut self) {
        if let Some(sample) = self.pending.take() {
            // SAFETY: as in `submit`; on failure keep the sample for later.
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
        for _ in 0..4 {
            if let Some(result) = self.process_output()? {
                return Ok(result);
            }
        }
        Err(Error::Decode("H.264 decoder output type".to_owned()))
    }

    /// `None`: the decoder changed its output format; ask again.
    fn process_output(&mut self) -> Result<Option<Option<Nv12Frame>>, Error> {
        let provides = self.info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let ours = if provides {
            None
        } else {
            let size = self
                .info
                .cbSize
                .max(self.geometry.stride as u32 * self.geometry.height * 2);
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
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                return Ok(Some(None));
            }
            Err(e)
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                    || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
            {
                let (geometry, info) = select_output(&self.transform, "H.264")?;
                self.geometry = geometry;
                self.info = info;
                return Ok(None);
            }
            Err(e) => return Err(Error::Decode(format!("H.264 ProcessOutput: {e}"))),
        }
        let Some(sample) = produced else {
            return Ok(Some(None));
        };
        // SAFETY: valid sample on this thread.
        let pts = unsafe { sample.GetSampleTime() }
            .map(|t| t as f64 / 10_000_000.0)
            .unwrap_or(0.0);
        let dur = unsafe { sample.GetSampleDuration() }
            .map(|t| t as f64 / 10_000_000.0)
            .unwrap_or(0.0);
        self.read_frame(&sample, pts, dur).map(|frame| Some(Some(frame)))
    }

    fn read_frame(&self, sample: &IMFSample, pts: f64, dur: f64) -> Result<Nv12Frame, Error> {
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
        // SAFETY: MFT message with no pointer payload.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
        }
        .map_err(|e| Error::Decode(format!("H.264 end of stream: {e}")))?;
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| Error::Decode(format!("H.264 drain: {e}")))?;
        Ok(())
    }

    pub fn is_drained(&self) -> bool {
        self.drained
    }

    /// Flush after a seek.
    pub fn flush(&mut self) {
        self.pending = None;
        self.drained = false;
        // SAFETY: MFT message with no pointer payload.
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = self.begin_streaming();
    }

    fn to_annexb(&self, data: &[u8], keyframe: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 256);
        if keyframe {
            for nal in self.sps.iter().chain(self.pps.iter()) {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        }
        let prefix = self.nal_len as usize;
        let mut pos = 0;
        while pos + prefix <= data.len() {
            let mut len = 0usize;
            for i in 0..prefix {
                len = (len << 8) | data[pos + i] as usize;
            }
            pos += prefix;
            if len == 0 || pos + len > data.len() {
                break;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&data[pos..pos + len]);
            pos += len;
        }
        // Fallback for a stream that already carries Annex B start codes.
        if out.is_empty() {
            out.extend_from_slice(data);
        }
        out
    }
}

fn set_guid(
    media_type: &windows::Win32::Media::MediaFoundation::IMFMediaType,
    key: &GUID,
    value: &GUID,
) -> Result<(), Error> {
    // SAFETY: plain attribute write on a valid media type.
    unsafe { media_type.SetGUID(key, value) }
        .map_err(|e| Error::Decode(format!("media type attribute: {e}")))
}

fn make_sample(data: &[u8], pts: i64, dur: i64) -> Result<IMFSample, Error> {
    debug_assert!(!data.is_empty());
    // SAFETY: MEDIA Foundation buffer/sample creation on this thread.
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
