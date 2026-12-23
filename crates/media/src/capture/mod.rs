//! Cameras and microphones as [`TrackSource`]s.
//!
//! `LUMEN_FAKE_MEDIA_DEVICES=1` replaces every device by the ones in
//! [`fake`]. Under automation (`LUMEN_AUTOMATION`) and without that variable
//! no device opens at all: a test must never look at the user.
//!
//! [`TrackSource`]: lumen_common::tracks::TrackSource

pub mod fake;

use lumen_common::permissions::{CameraFormat, CaptureRequest, CaptureResult};

/// Whether the fake devices are used.
pub fn faked() -> bool {
    std::env::var_os("LUMEN_FAKE_MEDIA_DEVICES").is_some_and(|v| !v.is_empty() && v != "0")
}

fn refused() -> bool {
    cfg!(test) || std::env::var_os("LUMEN_AUTOMATION").is_some()
}

/// What camera `id` offers. Blocks while the device is asked.
pub fn camera_formats(id: &str) -> Vec<CameraFormat> {
    if faked() {
        return fake::camera_formats(id);
    }
    if refused() {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        crate::sys::camera::formats(id)
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Open a device. Blocks until it runs or failed.
pub fn open(request: CaptureRequest) -> CaptureResult {
    if faked() {
        return fake::open(request);
    }
    if refused() {
        return Err("real capture devices are off under automation".to_owned());
    }
    #[cfg(windows)]
    match request {
        CaptureRequest::Camera { id, format } => crate::sys::camera::open(&id, format),
        CaptureRequest::Microphone {
            id,
            channels,
            voice,
        } => crate::sys::mic::open(&id, channels, voice),
    }
    #[cfg(not(windows))]
    {
        let _ = request;
        Err("no capture devices on this system".to_owned())
    }
}
