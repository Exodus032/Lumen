//! Windows' protections for the browser process.
//!
//! Set in the first line of `main`, before any thread, window or file. What
//! the linker does (data execution prevention, random addresses, system
//! libraries only from System32) is in lumen-shell's `build.rs` and `main.rs`.
//!
//! Not set, because it costs too much: shadow stacks (a mark in the program
//! file, which only LLD writes). They made scripts 11 % slower on a Zen 5.
//! Helpers have them.
//!
//! Not set, because the process needs it: starting other processes (opening
//! downloads and links of other programs, the helpers) and code made at run
//! time (WebAssembly is compiled; Explorer extensions in file dialogs and
//! printer drivers do it too). Helpers have both forbidden ([`crate::broker`]).

use std::io;

use windows_sys::Win32::System::Threading::{
    ProcessASLRPolicy, ProcessExtensionPointDisablePolicy, ProcessFontDisablePolicy,
    ProcessImageLoadPolicy, ProcessStrictHandleCheckPolicy,
};

use crate::sys;

/// `LUMEN_NO_HARDENING=1` leaves all of this off, for a third-party module
/// (input method, screen reader, Explorer extension) that cannot live with it.
pub const OFF_SWITCH: &str = "LUMEN_NO_HARDENING";

/// Protect this process. Each protection stands alone: the names of those
/// that Windows refused come back.
pub fn protect_process() -> Vec<(&'static str, io::Error)> {
    if std::env::var_os(OFF_SWITCH).is_some_and(|v| v == "1") {
        return Vec::new();
    }
    // `PROCESS_MITIGATION_*_POLICY`: the bits in the order of winnt.h.
    let steps = [
        ("heap", sys::heap_ends_on_corruption()),
        ("library folders", sys::libraries_from_system32()),
        // EnableBottomUpRandomization, EnableForceRelocateImages,
        // EnableHighEntropy
        ("addresses", sys::set_policy(ProcessASLRPolicy, 0b111)),
        // RaiseExceptionOnInvalidHandleReference,
        // HandleExceptionsPermanentlyEnabled
        (
            "handles",
            sys::set_policy(ProcessStrictHandleCheckPolicy, 0b11),
        ),
        // DisableExtensionPoints: no AppInit libraries, global window hooks,
        // old (non-TSF) input methods. Chrome does the same.
        (
            "extension points",
            sys::set_policy(ProcessExtensionPointDisablePolicy, 1),
        ),
        // NoRemoteImages, NoLowMandatoryLabelImages, PreferSystem32Images
        ("libraries", sys::set_policy(ProcessImageLoadPolicy, 0b111)),
        // DisableNonSystemFonts: for GDI, which draws none of the page's
        // text; Lumen reads font files itself.
        ("fonts", sys::set_policy(ProcessFontDisablePolicy, 1)),
    ];
    steps
        .into_iter()
        .filter_map(|(name, result)| Some((name, result.err()?)))
        .collect()
}
