//! Microphones through a shared-mode WASAPI capture stream.
//!
//! Windows converts to 48 kHz `f32`. With `voice` the stream has the
//! "communications" category, which turns on the echo cancellation, noise
//! suppression and gain control the system or the driver has.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use lumen_common::permissions::CaptureResult;
use lumen_common::tracks::{AUDIO_BLOCK, AUDIO_RATE, AudioBlock, TrackKind, TrackSource, now_us};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AudioCategory_Communications, AudioClientProperties,
    IAudioCaptureClient, IAudioClient, IAudioClient2, IMMDeviceEnumerator, eCapture,
    eCommunications, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{HSTRING, Interface};

use super::com::ComGuard;
use super::wasapi::{CLSID_MMDEVICE_ENUMERATOR, wave_format};

/// How often the stream is emptied: a block's length.
const POLL: Duration = Duration::from_millis(10);
const BUFFER_HNS: i64 = 2_000_000; // 200 ms

/// The endpoint id in a device interface path
/// (`\\?\SWD#MMDEVAPI#{0.0.1.00000000}.{guid}#{interface}`), as Windows'
/// device enumeration names microphones; an endpoint id stays as it is.
pub(super) fn endpoint_id(id: &str) -> &str {
    let Some((_, rest)) = id.split_once("MMDEVAPI#") else {
        return id;
    };
    rest.split_once('#').map_or(rest, |(endpoint, _)| endpoint)
}

/// Open microphone `id` (`default` and `communications`: the system's
/// choices).
pub fn open(id: &str, channels: u16, voice: bool) -> CaptureResult {
    let channels = channels.clamp(1, 2);
    let (stop, stopped) = channel::<()>();
    let source = TrackSource::new(TrackKind::Audio, move || drop(stop));
    let (ready, started) = channel();
    let (id, out) = (id.to_owned(), Arc::clone(&source));
    std::thread::Builder::new()
        .name("lumen-microphone".to_owned())
        .spawn(move || run(&id, channels, voice, &out, &stopped, &ready))
        .map_err(|e| e.to_string())?;
    started.recv().map_err(|e| e.to_string())??;
    Ok(source)
}

fn run(
    id: &str,
    channels: u16,
    voice: bool,
    out: &Arc<TrackSource>,
    stopped: &Receiver<()>,
    ready: &Sender<Result<(), String>>,
) {
    let _com = ComGuard::new();
    let (client, capture) = match start(id, channels, voice) {
        Ok(started) => started,
        Err(e) => {
            let _ = ready.send(Err(format!("microphone: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut waiting: Vec<f32> = Vec::new();
    // The callback's sender goes with the last track.
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(POLL) {
        if read(&capture, channels, out, &mut waiting).is_err() {
            // Unplugged, or taken for exclusive use.
            out.end();
            break;
        }
    }
    // SAFETY: valid client.
    let _ = unsafe { client.Stop() };
}

fn start(
    id: &str,
    channels: u16,
    voice: bool,
) -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
    // SAFETY: COM calls with valid interfaces; `format` is a complete
    // WAVEFORMATEXTENSIBLE that outlives `Initialize`.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, None, CLSCTX_ALL)?;
        let device = match id {
            "default" => enumerator.GetDefaultAudioEndpoint(eCapture, eConsole)?,
            "communications" => enumerator.GetDefaultAudioEndpoint(eCapture, eCommunications)?,
            id => enumerator.GetDevice(&HSTRING::from(endpoint_id(id)))?,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        if voice && let Ok(client) = client.cast::<IAudioClient2>() {
            let properties = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                eCategory: AudioCategory_Communications,
                ..Default::default()
            };
            let _ = client.SetClientProperties(&properties);
        }
        let format = wave_format(AUDIO_RATE, channels);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_HNS,
            0,
            std::ptr::addr_of!(format.Format),
            None,
        )?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok((client, capture))
    }
}

/// Hand on every whole block the stream has.
pub(super) fn read(
    capture: &IAudioCaptureClient,
    channels: u16,
    out: &TrackSource,
    waiting: &mut Vec<f32>,
) -> windows::core::Result<()> {
    let wanted = out.wanted();
    // SAFETY: valid client.
    while unsafe { capture.GetNextPacketSize()? } > 0 {
        let (mut ptr, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
        // SAFETY: valid out-pointers; released below.
        unsafe { capture.GetBuffer(&mut ptr, &mut frames, &mut flags, None, None)? };
        let len = frames as usize * usize::from(channels);
        if wanted {
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || ptr.is_null() {
                waiting.resize(waiting.len() + len, 0.0);
            } else {
                // SAFETY: `frames` frames of the format we asked for, valid
                // until `ReleaseBuffer`.
                waiting.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(ptr.cast::<f32>(), len)
                });
            }
        }
        // SAFETY: matches `GetBuffer`.
        unsafe { capture.ReleaseBuffer(frames)? };
    }
    if !wanted {
        waiting.clear();
        return Ok(());
    }
    let block = AUDIO_BLOCK * usize::from(channels);
    let blocks = waiting.len() / block;
    let now = now_us();
    let per_frame = 1e6 / f64::from(AUDIO_RATE);
    let recorded = waiting.len() / usize::from(channels);
    for (i, samples) in waiting.chunks_exact(block).enumerate() {
        let age = (recorded - i * AUDIO_BLOCK) as f64 * per_frame;
        out.push_audio(Arc::new(AudioBlock {
            channels,
            timestamp_us: now - age as i64,
            samples: samples.to_vec(),
        }));
    }
    waiting.drain(..blocks * block);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn endpoint_ids_come_out_of_interface_paths() {
        let id = "{0.0.1.00000000}.{ab0c-1}";
        let path = format!(r"\\?\SWD#MMDEVAPI#{id}#{{2eef81be-33fa-4800-9670-1cd474972c3f}}");
        assert_eq!(super::endpoint_id(&path), id);
        assert_eq!(super::endpoint_id(id), id);
    }
}
