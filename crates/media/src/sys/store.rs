//! Decoders that come as store packages: VP8/VP9 ("VP9 Video Extensions"),
//! HEVC ("HEVC Video Extensions") and AV1 ("AV1 Video Extension").
//!
//! They are located through `MFTEnumEx` (their CLSIDs are not part of the
//! SDK) and instantiated per player thread, like the H.264 MFT. The VP9 one
//! decodes VP8 too. Output is NV12, or P010 for more than 8 bits.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE,
    MFCreateMediaType, MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_AV1,
    MFVideoFormat_HEVC, MFVideoFormat_VP80, MFVideoFormat_VP90, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::CoTaskMemFree;

use super::card::Reader;
use super::com::ComGuard;
use super::nv12::{
    Geometry, OutputBuffer, make_sample, read_frame, seconds_to_100ns, select_output, set_threads,
};
use crate::convert::Nv12Frame;
use crate::mp4::hevc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreCodec {
    Vp8,
    Vp9,
    Hevc {
        /// Parameter sets, Annex B.
        headers: Vec<u8>,
        /// Length prefix width of the NAL units in the samples (1..=4).
        nal_len: u8,
        /// More than 8 bits: ask for them all.
        deep: bool,
    },
    Av1,
}

impl StoreCodec {
    fn subtype(&self) -> windows::core::GUID {
        match self {
            StoreCodec::Vp8 => MFVideoFormat_VP80,
            StoreCodec::Vp9 => MFVideoFormat_VP90,
            StoreCodec::Hevc { .. } => MFVideoFormat_HEVC,
            StoreCodec::Av1 => MFVideoFormat_AV1,
        }
    }

    fn deep(&self) -> bool {
        matches!(self, StoreCodec::Hevc { deep: true, .. })
    }

    fn label(&self) -> &'static str {
        match self {
            StoreCodec::Vp8 => "VP8",
            StoreCodec::Vp9 => "VP9",
            StoreCodec::Hevc { .. } => "HEVC",
            StoreCodec::Av1 => "AV1",
        }
    }
}

/// Whether a decoder for `codec` is installed.
pub fn installed(codec: &StoreCodec) -> bool {
    enumerate(codec).is_ok_and(|found| !found.is_empty())
}

/// The installed synchronous decoders, best one first. (Asynchronous ones
/// belong to graphics drivers and need a device.)
fn enumerate(codec: &StoreCodec) -> Result<Vec<IMFActivate>, Error> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec.subtype(),
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid pointers; the returned array is one CoTaskMemAlloc block
    // of `count` interfaces, which are moved out before it is freed.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )
        .map_err(|e| Error::Decode(format!("{} decoder enumeration: {e}", codec.label())))?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let found = (0..count as usize)
            .filter_map(|i| list.add(i).read())
            .collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn find_decoder(codec: &StoreCodec) -> Result<IMFTransform, Error> {
    let label = codec.label();
    let first = enumerate(codec)?.into_iter().next();
    let first = first.ok_or_else(|| Error::Decode(format!("no {label} decoder is installed")))?;
    // SAFETY: activate object on this MTA thread.
    unsafe { first.ActivateObject::<IMFTransform>() }
        .map_err(|e| Error::Decode(format!("{label} decoder MFT: {e}")))
}

/// One decoder. Create it on the thread that will use it (COM MTA).
pub struct StoreDecoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    geometry: Geometry,
    codec: StoreCodec,
    pending: Option<IMFSample>,
    output: OutputBuffer,
    /// It decodes on the graphics card.
    card: Option<Arc<Reader>>,
    started: bool,
    drained: bool,
    _com: ComGuard,
}

impl StoreDecoder {
    pub fn new(codec: StoreCodec, width: u32, height: u32) -> Result<StoreDecoder, Error> {
        StoreDecoder::with(codec, width, height, None, false)
    }

    /// One that gets to a picture far ahead soon ([`set_threads`]).
    pub fn hasty(codec: StoreCodec, width: u32, height: u32) -> Result<StoreDecoder, Error> {
        StoreDecoder::with(codec, width, height, None, true)
    }

    /// One that decodes on the graphics card, or an error.
    pub fn on_card(
        codec: StoreCodec,
        width: u32,
        height: u32,
        card: Arc<Reader>,
    ) -> Result<StoreDecoder, Error> {
        StoreDecoder::with(codec, width, height, Some(card), false)
    }

    fn with(
        codec: StoreCodec,
        width: u32,
        height: u32,
        card: Option<Arc<Reader>>,
        hasty: bool,
    ) -> Result<StoreDecoder, Error> {
        let com = ComGuard::new();
        let width = width.max(2) & !1;
        let height = height.max(2) & !1;
        let transform = find_decoder(&codec)?;
        if matches!(codec, StoreCodec::Hevc { .. } | StoreCodec::Av1) {
            let pixels = u64::from(width) * u64::from(height);
            set_threads(&transform, pixels, hasty);
        }
        if card.as_ref().is_some_and(|card| !card.attach(&transform)) {
            let label = codec.label();
            return Err(Error::Decode(format!("{label} decoder without the card")));
        }
        let input = unsafe { MFCreateMediaType() }
            .map_err(|e| Error::Decode(format!("MFCreateMediaType: {e}")))?;
        // SAFETY: plain attribute writes on a valid media type.
        unsafe {
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| Error::Decode(format!("{} input type: {e}", codec.label())))?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &codec.subtype())
                .map_err(|e| Error::Decode(format!("{} input type: {e}", codec.label())))?;
            input
                .SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)
                .map_err(|e| Error::Decode(format!("{} frame size: {e}", codec.label())))?;
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| Error::Decode(format!("{} interlace: {e}", codec.label())))?;
            if let StoreCodec::Hevc { headers, .. } = &codec
                && !headers.is_empty()
            {
                input
                    .SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, headers)
                    .map_err(|e| Error::Decode(format!("HEVC sequence header: {e}")))?;
            }
            transform
                .SetInputType(0, &input, 0)
                .map_err(|e| Error::Decode(format!("{} SetInputType: {e}", codec.label())))?;
        }
        // Unlike the H.264 MFT this decoder refuses input until an output
        // type has been selected, so negotiate it eagerly.
        let (geometry, info) = select_output(&transform, codec.label(), codec.deep())?;
        if card.is_some() {
            Reader::hold(&transform);
        }
        let mut decoder = StoreDecoder {
            transform,
            info,
            geometry,
            codec,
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
            // SAFETY: MFT messages with no pointer payload. (A COMMAND_FLUSH
            // here would drop the output type negotiated in `new`, leaving the
            // decoder unable to produce frames.)
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(|e| {
                        Error::Decode(format!("{} begin streaming: {e}", self.codec.label()))
                    })?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                    .map_err(|e| {
                        Error::Decode(format!("{} start of stream: {e}", self.codec.label()))
                    })?;
            }
            self.started = true;
        }
        Ok(())
    }

    /// Feed one coded frame as the container has it.
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        let annexb;
        let data = match &self.codec {
            StoreCodec::Hevc {
                headers, nal_len, ..
            } => {
                let headers = if keyframe { headers.as_slice() } else { &[] };
                annexb = hevc::to_annexb(headers, data, *nal_len, |b| b >> 1 & 63 == 33);
                &annexb
            }
            _ => data,
        };
        // (No unit in it.)
        if data.is_empty() {
            return Ok(());
        }
        let sample = make_sample(data, seconds_to_100ns(pts), seconds_to_100ns(dur))?;
        self.begin_streaming()?;
        self.drained = false;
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
                self.codec.label()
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
            let size = self.info.cbSize.max(
                self.geometry.stride as u32 * self.geometry.height.next_multiple_of(2) * 3 / 2,
            );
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
                return Ok(None);
            }
            Err(e)
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE
                    || e.code() == MF_E_TRANSFORM_TYPE_NOT_SET =>
            {
                let (geometry, info) =
                    select_output(&self.transform, self.codec.label(), self.codec.deep())?;
                self.geometry = geometry;
                self.info = info;
                return Ok(None);
            }
            Err(e) => {
                return Err(Error::Decode(format!(
                    "{} ProcessOutput: {e}",
                    self.codec.label()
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
        if let Some(card) = &self.card
            && let Some(frame) = card.frame(&sample, &self.geometry, pts, dur)
        {
            return Ok(Some(frame));
        }
        read_frame(&sample, &self.geometry, pts, dur).map(Some)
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
        // SAFETY: MFT messages without pointer payloads.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
        }
        .map_err(|e| Error::Decode(format!("{} end of stream: {e}", self.codec.label())))?;
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| Error::Decode(format!("{} drain: {e}", self.codec.label())))?;
        Ok(())
    }

    pub fn is_drained(&self) -> bool {
        self.drained
    }
}
