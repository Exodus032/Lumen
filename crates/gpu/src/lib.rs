//! # lumen-gpu — WebGL on the graphics card
//!
//! lumen-script knows WebGL: its state, its rules, its shading language. What
//! is left of a page's calls after that is a stream of [`command::Command`]s,
//! which a helper process without rights (`lumen_sandbox::Role::Webgl`) runs
//! with Direct3D 11 ([`serve`]); the driver never sees the browser process.
//! Finished pictures come back as pixels ([`Card::show`]).
//!
//! The card a screen is connected to and that needs the least power does it;
//! while a game has the screen the card is its alone ([`allowed`]).

#![deny(unsafe_code)]

pub mod command;
#[cfg(windows)]
mod link;
#[cfg(windows)]
mod sys;

#[cfg(windows)]
pub use link::{Card, Fill, Loss, allowed, game_runs, isolate, serve};
#[cfg(windows)]
pub use sys::adapter;

/// Whether a program has the whole screen to itself.
#[cfg(not(windows))]
pub fn game_runs() -> bool {
    false
}
