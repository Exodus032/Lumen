//! H.264 decoder wrapper around the Media Foundation decoder MFT.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    CMSH264DecoderMFT, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE, MFCreateMediaType,
    MFMediaType_Video, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::GUID;

use super::card::Reader;
use super::com::ComGuard;
use super::nv12::{
    Geometry, OutputBuffer, make_sample, read_frame, seconds_to_100ns, select_output, set_threads,
};
use crate::convert::{Crop, Nv12Frame};
use crate::mp4::hevc::to_annexb;
use crate::mp4::sps::parse_sps;

/// One H.264 decoder. Create it on the thread that will use it (COM MTA).
pub struct H264Decoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    geometry: Geometry,
    /// SPS and PPS, Annex B.
    headers: Vec<u8>,
    nal_len: u8,
    /// Input the MFT rejected with `MF_E_NOTACCEPTING`.
    pending: Option<IMFSample>,
    output: OutputBuffer,
    /// It decodes on the graphics card.
    card: Option<Arc<Reader>>,
    started: bool,
    drained: bool,
    _com: ComGuard,
}

impl H264Decoder {
    pub fn new(sps: &[Vec<u8>], pps: &[Vec<u8>], nal_len: u8) -> Result<H264Decoder, Error> {
        H264Decoder::with(sps, pps, nal_len, None, false)
    }

    /// One that gets to a picture far ahead soon ([`set_threads`]).
    pub fn hasty(sps: &[Vec<u8>], pps: &[Vec<u8>], nal_len: u8) -> Result<H264Decoder, Error> {
        H264Decoder::with(sps, pps, nal_len, None, true)
    }

    /// One that decodes on the graphics card, or an error.
    pub fn on_card(
        sps: &[Vec<u8>],
        pps: &[Vec<u8>],
        nal_len: u8,
        card: Arc<Reader>,
    ) -> Result<H264Decoder, Error> {
        H264Decoder::with(sps, pps, nal_len, Some(card), false)
    }

    fn with(
        sps: &[Vec<u8>],
        pps: &[Vec<u8>],
        nal_len: u8,
        card: Option<Arc<Reader>>,
        hasty: bool,
    ) -> Result<H264Decoder, Error> {
        let com = ComGuard::new();
        // SAFETY: COM factory call with a static CLSID; the MFT is used only
        // on this thread.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| Error::Decode(format!("H.264 decoder MFT: {e}")))?;

        let size = sps.first().and_then(|sps| parse_sps(sps));
        let pixels = size.map_or(0, |of| u64::from(of.width) * u64::from(of.height));
        set_threads(&transform, pixels, hasty);
        if card.as_ref().is_some_and(|card| !card.attach(&transform)) {
            return Err(Error::Decode("H.264 decoder without the card".to_owned()));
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
            deep: false,
        };
        let mut decoder = H264Decoder {
            transform,
            info,
            geometry,
            headers: sequence,
            nal_len: nal_len.min(4),
            pending: None,
            output: OutputBuffer::default(),
            card,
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

    /// Feed one coded frame: length-prefixed NAL units as stored in MP4, or
    /// with start codes if the prefix has no length.
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        let headers = if keyframe { &self.headers[..] } else { &[] };
        let annexb = to_annexb(headers, data, self.nal_len, |b| b & 31 == 7);
        // (No unit in it.)
        if annexb.is_empty() {
            return Ok(());
        }
        self.begin_streaming()?;
        self.drained = false;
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
            Some(self.output.sample(size)?)
        };
        let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(ours),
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
                self.output.unused(produced);
                return Ok(Some(None));
            }
            Err(e)
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                    || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
            {
                let (geometry, info) = select_output(&self.transform, "H.264", false)?;
                self.geometry = geometry;
                self.info = info;
                if self.card.is_some() {
                    Reader::hold(&self.transform);
                }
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
        if let Some(card) = &self.card
            && let Some(frame) = card.frame(&sample, &self.geometry, pts, dur)
        {
            return Ok(Some(Some(frame)));
        }
        read_frame(&sample, &self.geometry, pts, dur).map(|frame| Some(Some(frame)))
    }

    /// A frame the caller is done with: its memory serves the next one.
    pub fn recycle(&mut self, frame: Nv12Frame) {
        self.output.recycle(frame);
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
