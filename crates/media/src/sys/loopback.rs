//! What the computer plays, through WASAPI's process loopback: the sound of
//! all programs but this one, so that a call does not hear itself.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use lumen_common::permissions::CaptureResult;
use lumen_common::tracks::{AUDIO_RATE, TrackKind, TrackSource};
use windows::Win32::Foundation::{E_FAIL, E_NOINTERFACE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Vtbl,
    IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, IAgileObject};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

use super::com::ComGuard;
use super::wasapi::wave_format;

const CHANNELS: u16 = 2;
const POLL: Duration = Duration::from_millis(10);
const BUFFER_HNS: i64 = 2_000_000; // 200 ms
const PATIENCE: Duration = Duration::from_secs(5);

/// Whose sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// Every program but this one.
    Others,
    /// Only this one (the tests listen to nobody else).
    #[cfg(test)]
    Own,
}

pub fn open(which: Which) -> CaptureResult {
    let (stop, stopped) = channel::<()>();
    let source = TrackSource::new(TrackKind::Audio, move || drop(stop));
    let (ready, started) = channel();
    let out = Arc::clone(&source);
    std::thread::Builder::new()
        .name("lumen-system-sound".to_owned())
        .spawn(move || run(which, &out, &stopped, &ready))
        .map_err(|e| e.to_string())?;
    started.recv().map_err(|e| e.to_string())??;
    Ok(source)
}

fn run(
    which: Which,
    out: &Arc<TrackSource>,
    stopped: &Receiver<()>,
    ready: &Sender<Result<(), String>>,
) {
    let _com = ComGuard::new();
    let (client, capture) = match start(which) {
        Ok(started) => started,
        Err(e) => {
            let _ = ready.send(Err(format!("system sound: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut waiting: Vec<f32> = Vec::new();
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(POLL) {
        if super::mic::read(&capture, CHANNELS, out, &mut waiting).is_err() {
            out.end();
            break;
        }
    }
    // SAFETY: valid client.
    let _ = unsafe { client.Stop() };
}

/// `ActivateAudioInterfaceAsync` insists on somebody to tell. This is one
/// object for all calls, without state: [`start`] asks the operation itself.
/// It must be agile, that is, take the call on any thread.
#[repr(transparent)]
struct Nobody(*const IActivateAudioInterfaceCompletionHandler_Vtbl);

// SAFETY: it points to a constant.
unsafe impl Sync for Nobody {}

static NOBODY: Nobody = Nobody(&IActivateAudioInterfaceCompletionHandler_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: query,
        AddRef: count,
        Release: count,
    },
    ActivateCompleted: completed,
});

/// # Safety
/// As COM calls it: valid pointers, `this` is [`NOBODY`].
unsafe extern "system" fn query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let known = [
        IUnknown::IID,
        IAgileObject::IID,
        IActivateAudioInterfaceCompletionHandler::IID,
    ];
    // SAFETY: see above.
    unsafe {
        if known.contains(&*iid) {
            *out = this;
            return S_OK;
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

/// A static object needs no counting.
unsafe extern "system" fn count(_: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn completed(_: *mut c_void, _: *mut c_void) -> HRESULT {
    S_OK
}

fn start(which: Which) -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
    let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                // SAFETY: plain call.
                TargetProcessId: unsafe { GetCurrentProcessId() },
                ProcessLoopbackMode: match which {
                    Which::Others => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                    #[cfg(test)]
                    Which::Own => windows::Win32::Media::Audio::PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        },
    });
    // (Not dropped: that would free `params` as if COM had allocated it.)
    let mut blob = ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: a zeroed PROPVARIANT becomes a VT_BLOB one over `params`,
    // which outlives the activation; the union members written are those the
    // type tag names.
    unsafe {
        let inner = &mut *blob.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: std::ptr::addr_of_mut!(*params).cast(),
        };
    }
    // SAFETY: COM calls with valid interfaces and out-pointers; `format` is a
    // complete WAVEFORMATEXTENSIBLE that outlives `Initialize`.
    unsafe {
        let nobody = std::ptr::from_ref(&NOBODY).cast_mut().cast::<c_void>();
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*blob),
            IActivateAudioInterfaceCompletionHandler::from_raw_borrowed(&nobody),
        )?;
        let (mut result, mut unknown) = (HRESULT(0), None::<IUnknown>);
        let until = Instant::now() + PATIENCE;
        // (Until it is done it answers with an error.)
        while operation
            .GetActivateResult(&mut result, &mut unknown)
            .is_err()
        {
            if Instant::now() >= until {
                // `params` may still be read.
                std::mem::forget(params);
                return Err(E_FAIL.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        result.ok()?;
        let client: IAudioClient = unknown
            .ok_or(E_FAIL)?
            .cast()?;
        let format = wave_format(AUDIO_RATE, CHANNELS);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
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

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::tracks::Track;

    /// Only this process, which is silent: nobody else is heard.
    #[test]
    fn the_loopback_of_this_process_opens_and_closes() {
        let source = match open(Which::Own) {
            Ok(source) => source,
            Err(e) => {
                eprintln!("no process loopback here: {e}");
                return;
            }
        };
        let track = Track::new(&source);
        let reader = track.reader(8, None);
        // (It says nothing while nothing plays.)
        let _ = reader.next(Duration::from_millis(100));
        assert!(track.live());
    }
}
