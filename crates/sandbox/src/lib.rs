//! # lumen-sandbox — less to gain from a fault in Lumen
//!
//! - [`harden`]: Windows' protections for the browser process itself, set as
//!   the first thing in `main`.
//! - [`broker`]: helper processes with next to no rights (AppContainer, job,
//!   mitigations) for the decoders of pictures, fonts, sound, video and PDF.
//!   The helper is this program again, started with [`HELPER_ARG`]; what it
//!   does is up to the crates that own the decoders (`remote` modules of
//!   lumen-paint, lumen-text and lumen-media; lumen-gpu).
//! - [`partner`]: a process with the same few rights that talks on its own
//!   account (page engines, lumen-site).
//! - [`channel`]: how both sides talk: length-checked frames over pipes, and
//!   one block of shared memory for pixels.
//! - [`wire`]: typed, bounds-checked fields inside a frame.
//!
//! The browser trusts nothing a helper sends: every number is checked against
//! what the browser itself expects, and a helper that breaks the rules is
//! ended.

#![deny(unsafe_code)]

pub mod wire;

#[cfg(windows)]
pub mod broker;
#[cfg(windows)]
pub mod channel;
#[cfg(windows)]
pub mod harden;
#[cfg(windows)]
pub mod partner;
#[cfg(windows)]
#[allow(unsafe_code)]
mod sys;

/// Starts this program as a helper: `--lumen-helper=<role>:<control pipe>`.
pub const HELPER_ARG: &str = "--lumen-helper=";

/// What a helper process is for. Each has one process at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Raster pictures and compressed web fonts: nothing of Windows needed.
    Pictures,
    /// Sound and video: Media Foundation's decoders.
    Media,
    /// Video on the graphics card, and nothing else.
    Video,
    /// WebGL on the graphics card (lumen-gpu).
    Webgl,
    /// Windows' PDF renderer.
    Pdf,
    /// The page engines of one site (lumen-site). Every site has a process of
    /// its own.
    Site,
}

impl Role {
    pub const ALL: [Role; 6] = [
        Role::Pictures,
        Role::Media,
        Role::Video,
        Role::Webgl,
        Role::Pdf,
        Role::Site,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Role::Pictures => "pictures",
            Role::Media => "media",
            Role::Video => "video",
            Role::Webgl => "webgl",
            Role::Pdf => "pdf",
            Role::Site => "site",
        }
    }

    pub fn from_name(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.name() == name)
    }
}

/// The questions a [`Role::Pictures`] helper answers.
pub mod question {
    /// A raster picture (lumen-paint).
    pub const PICTURE: u8 = 1;
    /// The size of a still raster picture (lumen-paint).
    pub const PICTURE_SIZE: u8 = 3;
    /// A WOFF or WOFF2 file (lumen-text).
    pub const FONT: u8 = 2;
}

/// Why the other side gave no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The helper could not be started.
    Unavailable,
    /// The helper ended (or was ended because it hung or broke the rules);
    /// what it knew is gone.
    Lost,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Failure::Unavailable => "the decoder process did not start",
            Failure::Lost => "the decoder process stopped",
        })
    }
}

impl std::error::Error for Failure {}
