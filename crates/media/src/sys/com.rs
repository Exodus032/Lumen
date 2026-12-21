//! COM / Media Foundation lifetime management.

use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Initializes COM (multithreaded apartment) for the lifetime of the value.
///
/// Every thread that touches Media Foundation or WASAPI creates one. `S_FALSE`
/// (already initialized on this thread) is fine; a changed apartment model is
/// not, and then the guard does not uninitialize.
pub struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn new() -> ComGuard {
        // SAFETY: no pointer arguments; MTA is the documented mode for media
        // worker threads.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard {
            initialized: hr.0 == 0,
        }
    }
}

impl Default for ComGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: balanced with the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Initialize Media Foundation for this process (`MFSTARTUP_FULL`).
///
/// Refcounted by the platform: every successful call needs one `MFShutdown`
/// (the process exit path handles it). Fails on Windows N / Server Core (no
/// media components).
pub fn mf_startup() -> windows::core::Result<()> {
    // SAFETY: `MFStartup` has no pointer parameters; the constants are the
    // ones the API documents.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }
}
