//! Engine preferences the user changes at run time (phase 4, PLAN.md §10.4).
//!
//! The shell owns the settings file and stores the engine-relevant subset
//! here; every engine component reads it lock-free when it needs it, so a
//! change applies to the next navigation / request without restarting tabs:
//!
//! - `javascript` — read by `lumen-page` when a navigation starts (a
//!   document keeps the scripting mode it was parsed with).
//! - `block_third_party_cookies` — read by `lumen-net` per request, using
//!   [`crate::net::Request::top_level`].
//! - `do_not_track` / `global_privacy_control` — `lumen-net` adds `DNT: 1` /
//!   `Sec-GPC: 1` to every HTTP request; `lumen-script` exposes
//!   `navigator.doNotTrack` / `navigator.globalPrivacyControl`.
//! - `throttle_background` — hidden tabs run script timers at ≤ 1 Hz and no
//!   animation frames (`EngineCommand::SetVisible`); off = hidden tabs keep
//!   normal timer rates (still no frames, no rAF). Read by `lumen-page`.
//! - `download_pdfs` — PDF navigations download instead of opening in the
//!   built-in viewer (Chrome's "Download PDFs"). Read by `lumen-page`.
//! - `ask_when_slow` — somebody can ask the user about a script that runs too
//!   long ([`crate::msg::EngineEvent::Unresponsive`]); off = a time limit.
//! - `dark` — pages are to be dark (`prefers-color-scheme`): `lumen-net` tells
//!   the sites that ask with `Accept-CH`.
//! - `block_ads`, `answer_cookie_windows`, `dark_pages` — what holds for a site
//!   without a switch of its own
//!   ([`crate::permissions::PermissionStore::switched`]).

use std::sync::atomic::{AtomicU16, Ordering};

/// One consistent snapshot of the engine preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Prefs {
    pub javascript: bool,
    pub block_third_party_cookies: bool,
    pub do_not_track: bool,
    pub global_privacy_control: bool,
    pub throttle_background: bool,
    pub download_pdfs: bool,
    pub ask_when_slow: bool,
    pub dark: bool,
    /// Films may be decoded on the graphics card.
    pub hardware_video: bool,
    pub block_ads: bool,
    pub answer_cookie_windows: bool,
    pub dark_pages: bool,
}

impl Default for Prefs {
    /// JavaScript on and background throttling on, privacy options off
    /// (the behaviour before phase 4).
    fn default() -> Prefs {
        Prefs {
            javascript: true,
            block_third_party_cookies: false,
            do_not_track: false,
            global_privacy_control: false,
            throttle_background: true,
            download_pdfs: false,
            ask_when_slow: false,
            dark: false,
            hardware_video: false,
            block_ads: false,
            answer_cookie_windows: false,
            dark_pages: false,
        }
    }
}

const JAVASCRIPT: u16 = 1;
const BLOCK_THIRD_PARTY_COOKIES: u16 = 2;
const DO_NOT_TRACK: u16 = 4;
const GLOBAL_PRIVACY_CONTROL: u16 = 8;
const THROTTLE_BACKGROUND: u16 = 16;
const DOWNLOAD_PDFS: u16 = 32;
const ASK_WHEN_SLOW: u16 = 64;
const DARK: u16 = 128;
const HARDWARE_VIDEO: u16 = 256;
const BLOCK_ADS: u16 = 512;
const ANSWER_COOKIE_WINDOWS: u16 = 1024;
const DARK_PAGES: u16 = 2048;

impl Prefs {
    fn bits(self) -> u16 {
        (if self.javascript { JAVASCRIPT } else { 0 })
            | (if self.block_third_party_cookies {
                BLOCK_THIRD_PARTY_COOKIES
            } else {
                0
            })
            | (if self.do_not_track { DO_NOT_TRACK } else { 0 })
            | (if self.global_privacy_control {
                GLOBAL_PRIVACY_CONTROL
            } else {
                0
            })
            | (if self.throttle_background {
                THROTTLE_BACKGROUND
            } else {
                0
            })
            | (if self.download_pdfs { DOWNLOAD_PDFS } else { 0 })
            | (if self.ask_when_slow { ASK_WHEN_SLOW } else { 0 })
            | (if self.dark { DARK } else { 0 })
            | (if self.hardware_video {
                HARDWARE_VIDEO
            } else {
                0
            })
            | (if self.block_ads { BLOCK_ADS } else { 0 })
            | (if self.answer_cookie_windows {
                ANSWER_COOKIE_WINDOWS
            } else {
                0
            })
            | (if self.dark_pages { DARK_PAGES } else { 0 })
    }

    fn from_bits(bits: u16) -> Prefs {
        Prefs {
            javascript: bits & JAVASCRIPT != 0,
            block_third_party_cookies: bits & BLOCK_THIRD_PARTY_COOKIES != 0,
            do_not_track: bits & DO_NOT_TRACK != 0,
            global_privacy_control: bits & GLOBAL_PRIVACY_CONTROL != 0,
            throttle_background: bits & THROTTLE_BACKGROUND != 0,
            download_pdfs: bits & DOWNLOAD_PDFS != 0,
            ask_when_slow: bits & ASK_WHEN_SLOW != 0,
            dark: bits & DARK != 0,
            hardware_video: bits & HARDWARE_VIDEO != 0,
            block_ads: bits & BLOCK_ADS != 0,
            answer_cookie_windows: bits & ANSWER_COOKIE_WINDOWS != 0,
            dark_pages: bits & DARK_PAGES != 0,
        }
    }
}

/// Process-wide, shared through `Arc` ([`crate::EngineServices::prefs`]);
/// written by the shell, read by any thread. One atomic byte, so a reader
/// always sees a whole snapshot.
#[derive(Debug)]
pub struct EnginePrefs(AtomicU16);

impl EnginePrefs {
    pub fn new(prefs: Prefs) -> EnginePrefs {
        EnginePrefs(AtomicU16::new(prefs.bits()))
    }

    /// The current preferences.
    pub fn get(&self) -> Prefs {
        Prefs::from_bits(self.0.load(Ordering::Relaxed))
    }

    /// Replace all preferences at once (the shell, after a settings change).
    pub fn set(&self, prefs: Prefs) {
        self.0.store(prefs.bits(), Ordering::Relaxed);
    }
}

impl Default for EnginePrefs {
    fn default() -> EnginePrefs {
        EnginePrefs::new(Prefs::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let p = EnginePrefs::default();
        assert_eq!(p.get(), Prefs::default());
        let all = Prefs {
            javascript: false,
            block_third_party_cookies: true,
            do_not_track: true,
            global_privacy_control: true,
            throttle_background: false,
            download_pdfs: true,
            ask_when_slow: true,
            dark: true,
            hardware_video: true,
            block_ads: true,
            answer_cookie_windows: true,
            dark_pages: true,
        };
        p.set(all);
        assert_eq!(p.get(), all);
    }

    #[test]
    fn each_has_a_bit_of_its_own() {
        for i in 0..u16::BITS {
            let bits = 1 << i;
            let back = Prefs::from_bits(bits).bits();
            assert!(back == bits || back == 0, "{bits:b} became {back:b}");
        }
    }
}
