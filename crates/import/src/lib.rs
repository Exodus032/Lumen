//! # lumen-import — browser data import
//!
//! Copies bookmarks, history and cookies out of installed browsers so the
//! settings page can offer a one-click import:
//!
//! ```text
//! settings page ──about:import?from=chrome&profile=Default&what=all──▶ shell
//!                                                                       │
//!                                   lumen_import::run(...) on a helper thread
//!                                                                       ▼
//!                          read-only SQLite reader / JSON  ──▶ Extracted
//! ```
//!
//! Everything runs against the other browser's live files through a
//! read-only pager (with `-wal` support); nothing is copied and nothing in
//! the other browser's profile is written.
//!
//! Known limit: Chromium 127+ seals cookies with app-bound encryption (`v20`)
//! whose key only the browser's own IElevator service can reach, so Chromium
//! cookies are frequently skipped (reported as a note, never as an error).
//! Firefox cookies are plaintext and import fully.

#![deny(unsafe_code)]

pub mod crypto;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod dpapi;
pub mod json;
pub mod source;
pub mod sqlite;

use lumen_common::Error;
pub use source::{Bookmark, Browser, Cookie, Extracted, Kind, Profile, Visit};

/// Everything a profile import produced.
#[derive(Debug, Default)]
pub struct Report {
    /// Profiles offered by [`detect`].
    pub found: usize,
    pub bookmarks: Vec<Bookmark>,
    pub visits: Vec<Visit>,
    pub cookies: Vec<Cookie>,
    /// Source descriptions for the UI ("Google Chrome › Your Chrome").
    pub sources: Vec<String>,
    pub notes: Vec<String>,
    /// Hard failures per source; the rest still imported.
    pub errors: Vec<String>,
}

/// Profiles of every installed browser.
pub fn detect() -> Vec<Profile> {
    source::detect()
}

/// Import `kinds` from every profile of browser `id` (all profiles when
/// `profile` is empty).
pub fn import(browser: &str, profile: &str, kinds: &[Kind]) -> Report {
    let mut report = Report::default();
    let profiles = source::detect_browser(browser);
    report.found = profiles.len();
    if profiles.is_empty() {
        report.errors.push(format!("{browser}: not installed"));
        return report;
    }
    for p in profiles
        .iter()
        .filter(|p| profile.is_empty() || p.label == profile)
    {
        let source = format!("{} › {}", p.browser.name, p.label);
        let mut extracted = source::extract(p, kinds);
        for (kind, e) in &extracted.errors {
            let kind = kind.label();
            report.errors.push(match e {
                Error::Decode(_) => format!("Damaged and left out: {kind} of {source}."),
                e => format!("Not readable: {kind} of {source} ({e})."),
            });
        }
        if extracted.errors.len() < kinds.len() {
            report.sources.push(source);
        }
        report.notes.append(&mut extracted.notes);
        report.bookmarks.append(&mut extracted.bookmarks);
        report.visits.append(&mut extracted.visits);
        report.cookies.append(&mut extracted.cookies);
    }
    report
}

impl Report {
    /// `true` when no source failed outright.
    pub fn errors_free(&self) -> bool {
        self.errors.is_empty()
    }
}

/// `true` if `s` is an `about:import` URL.
pub fn is_import_url(s: &str) -> bool {
    s.starts_with("about:import?") || s == "about:import"
}

/// The browsers linked on the settings page, if any are installed.
pub fn installed() -> Vec<Profile> {
    source::detect()
}
