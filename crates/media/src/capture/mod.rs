//! Cameras, microphones and shared displays as [`TrackSource`]s.
//!
//! `LUMEN_FAKE_MEDIA_DEVICES=1` replaces every device by the ones in
//! [`fake`]. Under automation (`LUMEN_AUTOMATION`) and without that variable
//! no device opens at all: a test must never look at the user.
//!
//! [`TrackSource`]: lumen_common::tracks::TrackSource

pub mod display;
pub mod fake;

use std::any::Any;
use std::sync::Arc;

use lumen_common::permissions::{CameraFormat, CaptureRequest, CaptureResult, MediaDevice};

/// Whether the fake devices are used.
pub fn faked() -> bool {
    std::env::var_os("LUMEN_FAKE_MEDIA_DEVICES").is_some_and(|v| !v.is_empty() && v != "0")
}

fn refused() -> bool {
    cfg!(test) || std::env::var_os("LUMEN_AUTOMATION").is_some()
}

/// The devices there are (none opens for it). Blocks while the system lists
/// them.
pub fn devices() -> Vec<MediaDevice> {
    if faked() {
        return fake::devices();
    }
    #[cfg(windows)]
    {
        crate::sys::devices::list()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Call `changed` when a device comes or goes, until the guard is dropped.
/// (The fake ones stay.)
pub fn watch(changed: &Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn Any + Send>> {
    if faked() {
        return None;
    }
    #[cfg(windows)]
    {
        crate::sys::devices::watch(changed)
    }
    #[cfg(not(windows))]
    {
        let _ = changed;
        None
    }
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
