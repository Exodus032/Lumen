//! Opus decoder wrapper around Media Foundation's "Microsoft Opus Audio
//! Decoder MFT" (present on stock Windows 11; WebM's `A_OPUS` track).

use std::mem::ManuallyDrop;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_MT_USER_DATA, MFAudioFormat_Float, MFAudioFormat_Opus, MFAudioFormat_PCM, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFT_CATEGORY_AUDIO_DECODER,
    MFT_ENUM_FLAG_ALL, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
};
use windows::Win32::System::Com::CoTaskMemFree;

use super::com::ComGuard;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputFormat {
    /// 32-bit float, interleaved.
    Float,
    /// Signed 16-bit PCM, interleaved.
    Pcm16,
}

/// Whether the Opus decoder MFT is installed (used by the MIME checks).
pub fn available() -> bool {
    enumerate().map(|count| count > 0).unwrap_or(false)
}

fn enumerate() -> Result<u32, Error> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: MFAudioFormat_Opus,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: MFAudioFormat_Float,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid out-pointers; the array is one CoTaskMemAlloc block.
    let result = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_DECODER,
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
    result.map_err(|e| Error::Decode(format!("Opus decoder enumeration: {e}")))?;
    Ok(count)
}

fn find_decoder() -> Result<IMFTransform, Error> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: MFAudioFormat_Opus,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: MFAudioFormat_Float,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid out-pointers; the activate array is freed right after the
    // first entry is read.
    let result = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_DECODER,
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
        Error::Decode("no Opus decoder MFT is installed on this system".to_owned())
    })?;
    // SAFETY: activate object on this MTA thread.
    unsafe { activate.ActivateObject::<IMFTransform>() }
        .map_err(|e| Error::Decode(format!("Opus decoder MFT: {e}")))
}

/// One Opus decoder. Create it on the thread using it.
pub struct OpusDecoder {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    format: OutputFormat,
    sample_rate: u32,
    channels: u16,
    pending: Option<IMFSample>,
    started: bool,
    drained: bool,
    _com: ComGuard,
}

impl OpusDecoder {
    /// `codec_private` is the WebM `CodecPrivate` (an OpusHead packet).
    pub fn new(codec_private: &[u8], rate: u32, channels: u16) -> Result<OpusDecoder, Error> {
        let com = ComGuard::new();
        let rate = rate.max(8000);
        let channels = channels.max(1) as u32;
        let transform = find_decoder()?;

        let input = unsafe { MFCreateMediaType() }
            .map_err(|e| Error::Decode(format!("MFCreateMediaType: {e}")))?;
        // SAFETY: attribute writes on a valid media type.
        unsafe {
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|e| Error::Decode(format!("Opus input type: {e}")))?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Opus)
                .map_err(|e| Error::Decode(format!("Opus input type: {e}")))?;
            input
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
                .map_err(|e| Error::Decode(format!("Opus channels: {e}")))?;
            input
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
                .map_err(|e| Error::Decode(format!("Opus rate: {e}")))?;
            if codec_private.starts_with(b"OpusHead") {
                input
                    .SetBlob(&MF_MT_USER_DATA, codec_private)
                    .map_err(|e| Error::Decode(format!("Opus user data: {e}")))?;
            }
            transform
                .SetInputType(0, &input, 0)
                .map_err(|e| Error::Decode(format!("Opus SetInputType: {e}")))?;
        }

        let (format, rate, channels, info) = select_output(&transform, rate, channels as u16)?;
        let mut decoder = OpusDecoder {
            transform,
            info,
            format,
            sample_rate: rate,
            channels,
            pending: None,
            started: false,
            drained: false,
            _com: com,
        };
        decoder.begin_streaming()?;
        Ok(decoder)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    fn begin_streaming(&mut self) -> Result<(), Error> {
        if !self.started {
            // SAFETY: MFT messages without pointer payload.
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(|e| Error::Decode(format!("Opus begin streaming: {e}")))?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                    .map_err(|e| Error::Decode(format!("Opus start of stream: {e}")))?;
            }
            self.started = true;
        }
        Ok(())
    }

    /// Feed one raw Opus packet.
    pub fn push(&mut self, data: &[u8], pts: f64) -> Result<(), Error> {
        self.begin_streaming()?;
        self.drained = false;
        let sample = make_sample(data, (pts.max(0.0) * 10_000_000.0) as i64)?;
        if let Some(previous) = self.pending.take() {
            self.submit(previous)?;
        }
        self.submit(sample)
    }

    fn submit(&mut self, sample: IMFSample) -> Result<(), Error> {
        // SAFETY: sample is used only on this thread.
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.pending = Some(sample);
                Ok(())
            }
            Err(e) => Err(Error::Decode(format!("Opus ProcessInput: {e}"))),
        }
    }

    fn retry_pending(&mut self) {
        if let Some(sample) = self.pending.take() {
            // SAFETY: as in `submit`.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => self.pending = Some(sample),
                Err(_) => {}
            }
        }
    }

    /// Pull one buffer of interleaved f32 samples.
    pub fn pull(&mut self) -> Result<Option<Vec<f32>>, Error> {
        self.retry_pending();
        let provides = self.info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let ours = if provides {
            None
        } else {
            let size = self.info.cbSize.max(16 * 1024);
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
        // SAFETY: one output buffer for stream 0.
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
                let (format, rate, channels, info) =
                    select_output(&self.transform, self.sample_rate, self.channels)?;
                self.format = format;
                self.sample_rate = rate;
                self.channels = channels;
                self.info = info;
                return Ok(None);
            }
            Err(e) => return Err(Error::Decode(format!("Opus ProcessOutput: {e}"))),
        }
        let Some(sample) = produced else {
            return Ok(None);
        };
        self.read_pcm(&sample).map(Some)
    }

    fn read_pcm(&self, sample: &IMFSample) -> Result<Vec<f32>, Error> {
        // SAFETY: COM buffer access; slice valid until `Unlock`.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| Error::Decode(format!("ConvertToContiguousBuffer: {e}")))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut max = 0u32;
        let mut current = 0u32;
        // SAFETY: valid out-pointers; `Unlock` below always runs.
        unsafe { buffer.Lock(&mut ptr, Some(&mut max), Some(&mut current)) }
            .map_err(|e| Error::Decode(format!("audio buffer lock: {e}")))?;
        if ptr.is_null() {
            let _ = unsafe { buffer.Unlock() };
            return Ok(Vec::new());
        }
        let len = current as usize;
        // SAFETY: `current` valid bytes at `ptr`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        let pcm = match self.format {
            OutputFormat::Float => bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
            OutputFormat::Pcm16 => bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
                .collect(),
        };
        // SAFETY: matches the successful lock.
        let _ = unsafe { buffer.Unlock() };
        Ok(pcm)
    }

    /// Signal end of stream; drain with [`Self::pull`].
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
        .map_err(|e| Error::Decode(format!("Opus end of stream: {e}")))?;
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| Error::Decode(format!("Opus drain: {e}")))?;
        Ok(())
    }

    pub fn flush(&mut self) {
        self.pending = None;
        self.drained = false;
        // SAFETY: MFT message without pointer payload.
        let _ = unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = self.begin_streaming();
    }
}

/// Prefer float output; fall back to 16-bit PCM.
fn select_output(
    transform: &IMFTransform,
    rate: u32,
    channels: u16,
) -> Result<(OutputFormat, u32, u16, MFT_OUTPUT_STREAM_INFO), Error> {
    let mut chosen = None;
    for index in 0..8u32 {
        let Ok(candidate) = (unsafe { transform.GetOutputAvailableType(0, index) }) else {
            break;
        };
        let Ok(subtype) = (unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        if subtype == MFAudioFormat_Float {
            chosen = Some((candidate, OutputFormat::Float));
            break;
        }
        if subtype == MFAudioFormat_PCM && chosen.is_none() {
            chosen = Some((candidate, OutputFormat::Pcm16));
        }
    }
    let (output, format) = chosen
        .ok_or_else(|| Error::Decode("Opus decoder offers no float/PCM output type".to_owned()))?;
    // SAFETY: setting an advertised output type.
    unsafe { transform.SetOutputType(0, &output, 0) }
        .map_err(|e| Error::Decode(format!("Opus SetOutputType: {e}")))?;
    let out_rate = unsafe { output.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
        .unwrap_or(rate)
        .max(8000);
    let out_channels = unsafe { output.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
        .unwrap_or(channels as u32)
        .clamp(1, 8) as u16;
    let bits = unsafe { output.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) }.ok();
    let format = match (format, bits) {
        (OutputFormat::Pcm16, _) | (_, Some(16)) => OutputFormat::Pcm16,
        _ => OutputFormat::Float,
    };
    // SAFETY: valid transform.
    let info = unsafe { transform.GetOutputStreamInfo(0) }
        .map_err(|e| Error::Decode(format!("GetOutputStreamInfo: {e}")))?;
    Ok((format, out_rate, out_channels, info))
}

fn make_sample(data: &[u8], pts: i64) -> Result<IMFSample, Error> {
    if data.is_empty() {
        return Err(Error::Decode("empty Opus packet".to_owned()));
    }
    // SAFETY: buffer/sample creation on this thread.
    let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
        .map_err(|e| Error::Decode(format!("MFCreateMemoryBuffer: {e}")))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut max = 0u32;
    unsafe { buffer.Lock(&mut ptr, Some(&mut max), None) }
        .map_err(|e| Error::Decode(format!("audio buffer lock: {e}")))?;
    if ptr.is_null() || max < data.len() as u32 {
        let _ = unsafe { buffer.Unlock() };
        return Err(Error::Decode("Opus input buffer too small".to_owned()));
    }
    // SAFETY: `max` writable bytes.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
    let _ = unsafe { buffer.Unlock() };
    unsafe { buffer.SetCurrentLength(data.len() as u32) }
        .map_err(|e| Error::Decode(format!("SetCurrentLength: {e}")))?;
    let sample =
        unsafe { MFCreateSample() }.map_err(|e| Error::Decode(format!("MFCreateSample: {e}")))?;
    unsafe {
        sample
            .AddBuffer(&buffer)
            .map_err(|e| Error::Decode(format!("AddBuffer: {e}")))?;
        sample
            .SetSampleTime(pts)
            .map_err(|e| Error::Decode(format!("SetSampleTime: {e}")))?;
    }
    Ok(sample)
}
