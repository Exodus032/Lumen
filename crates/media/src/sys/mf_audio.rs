//! `decodeAudioData` via a Media Foundation source reader (MP3, AAC/M4A,
//! WMA). Part of the `sys` unsafe island: the reader, media
//! types and COM buffer access are platform calls.

#![allow(unsafe_code)]

use std::sync::mpsc;
use std::time::Duration;

use lumen_common::media::AudioBufferData;

use super::com::{ComGuard, mf_startup};
use crate::webaudio::decode::resample;

/// A decoder silent for this long never returns (seen with the FLAC one).
const STALLED: Duration = Duration::from_secs(20);

/// The file being decoded, deleted afterwards.
struct TempFile(std::path::PathBuf);

impl TempFile {
    // Media Foundation demuxes from a file; decodeAudioData payloads are
    // small, so one temporary file per decode is acceptable and keeps the
    // COM byte-stream code out of this crate.
    fn new(bytes: &[u8]) -> Result<TempFile, String> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("lumen-decode-{}-{}.bin", std::process::id(), n);
        let file = TempFile(std::env::temp_dir().join(name));
        std::fs::write(&file.0, bytes).map_err(|e| e.to_string())?;
        Ok(file)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Decode any file Media Foundation can demux (MP3, AAC/M4A, WMA) to PCM at
/// `target_rate`. It runs on a thread of its own, left behind when the
/// decoder hangs.
pub fn decode_media(bytes: &[u8], target_rate: f64) -> Result<AudioBufferData, String> {
    let file = TempFile::new(bytes)?;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("lumen-audio-file".to_owned())
        .spawn(move || {
            let result = read_file(&file, target_rate, || {
                let _ = sender.send(None);
            });
            let _ = sender.send(Some(result));
        })
        .map_err(|e| format!("audio decoder thread: {e}"))?;
    loop {
        match receiver.recv_timeout(STALLED) {
            Ok(None) => {}
            Ok(Some(result)) => return result,
            Err(_) => return Err("the audio decoder stopped responding".to_owned()),
        }
    }
}

/// `progress` is called before each packet.
fn read_file(
    file: &TempFile,
    target_rate: f64,
    progress: impl Fn(),
) -> Result<AudioBufferData, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaType, IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
        MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
        MF_SOURCE_READERF_ENDOFSTREAM, MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateMediaType,
        MFCreateSourceReaderFromURL, MFMediaType_Audio,
    };
    use windows::core::PCWSTR;

    static MF_READY: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| mf_startup().is_ok());
    let _com = ComGuard::new();
    if !*MF_READY {
        return Err("Media Foundation is not available".to_owned());
    }

    let wide: Vec<u16> = file
        .0
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: valid null-terminated path and no attributes.
    let reader: IMFSourceReader =
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None) }
            .map_err(|e| format!("open audio: {e}"))?;
    let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    // SAFETY: standard source-reader configuration.
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(|e| format!("audio stream select: {e}"))?;
        reader
            .SetStreamSelection(stream, true)
            .map_err(|e| format!("audio stream select: {e}"))?;
    }
    let native = unsafe { reader.GetNativeMediaType(stream, 0) }
        .map_err(|e| format!("audio native type: {e}"))?;
    let channels = unsafe { native.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
        .unwrap_or(2)
        .clamp(1, 32);
    let rate = target_rate.clamp(3000.0, 768_000.0) as u32;

    let mut chosen: Option<(IMFMediaType, bool)> = None;
    for float in [true, false] {
        let Ok(t) = (unsafe { MFCreateMediaType() }) else {
            continue;
        };
        // SAFETY: attribute writes on a fresh media type.
        unsafe {
            let _ = t.CopyAllItems(&native);
            let _ = t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
            let _ = t.SetGUID(
                &MF_MT_SUBTYPE,
                if float {
                    &MFAudioFormat_Float
                } else {
                    &MFAudioFormat_PCM
                },
            );
            let _ = t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels);
            let _ = t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate);
        }
        if unsafe { reader.SetCurrentMediaType(stream, None, &t) }.is_ok() {
            chosen = Some((t, float));
            break;
        }
    }
    let Some((_output_type, float)) = chosen else {
        return Err("audio decoder offers no PCM output".to_owned());
    };
    // The source reader may pick a different rate/channel count than asked
    // (e.g. no resampler in "Windows N"); use what it actually produces.
    let current = unsafe { reader.GetCurrentMediaType(stream) }
        .map_err(|e| format!("audio output type: {e}"))?;
    let out_rate = unsafe { current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
        .unwrap_or(rate)
        .max(3000);
    let out_channels = unsafe { current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
        .unwrap_or(channels)
        .clamp(1, 32);
    let bits = unsafe { current.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) }.unwrap_or(if float {
        32
    } else {
        16
    });

    let mut interleaved: Vec<f32> = Vec::new();
    let max_samples = (out_rate as usize * out_channels as usize) * 60 * 30; // 30 min cap
    let mut guard = 0usize;
    loop {
        progress();
        guard += 1;
        if guard > 500_000 {
            return Err("audio decode did not finish".to_owned());
        }
        let mut actual = 0u32;
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample: Option<windows::Win32::Media::MediaFoundation::IMFSample> = None;
        // SAFETY: out pointers are initialized locals.
        if let Err(e) = unsafe {
            reader.ReadSample(
                stream,
                0,
                Some(&mut actual),
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )
        } {
            return Err(format!("audio read: {e}"));
        }
        let _ = timestamp;
        if let Some(sample) = sample {
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }
                .map_err(|e| format!("audio buffer: {e}"))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut max_len = 0u32;
            let mut cur_len = 0u32;
            // SAFETY: documented Lock/Unlock pair.
            unsafe { buffer.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len)) }
                .map_err(|e| format!("audio lock: {e}"))?;
            if !ptr.is_null() && cur_len > 0 {
                let bytes = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
                match (float, bits) {
                    (true, _) => interleaved.extend(
                        bytes
                            .chunks_exact(4)
                            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    ),
                    (false, 32) => interleaved.extend(bytes.chunks_exact(4).map(|b| {
                        i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0
                    })),
                    (false, 24) => {
                        interleaved.extend(bytes.chunks_exact(3).map(|b| {
                            i32::from_le_bytes([0, b[0], b[1], b[2]]) as f32 / 8_388_608.0
                        }))
                    }
                    _ => interleaved.extend(
                        bytes
                            .chunks_exact(2)
                            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0),
                    ),
                }
            }
            let _ = unsafe { buffer.Unlock() };
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        if interleaved.len() >= max_samples {
            break;
        }
        if actual == u32::MAX {
            break;
        }
    }

    let channels = out_channels as usize;
    let frames = interleaved.len() / channels;
    let mut chans: Vec<Vec<f32>> = vec![Vec::with_capacity(frames); channels];
    for (i, v) in interleaved.into_iter().enumerate() {
        chans[i % channels].push(v);
    }
    if (target_rate - out_rate as f64).abs() > 0.5 {
        for chan in &mut chans {
            *chan = resample(chan, out_rate as f64, target_rate);
        }
        return Ok(AudioBufferData {
            sample_rate: target_rate,
            channels: chans,
        });
    }
    Ok(AudioBufferData {
        sample_rate: out_rate as f64,
        channels: chans,
    })
}
