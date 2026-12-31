//! # lumen-site — page engines in processes without rights
//!
//! Every site has a process of its own with the rights of a decoder: no
//! files, no network, no windows, no other processes. The browser process
//! does for it what needs rights, after checking that the site may have it.
//! What an engine says about itself is never believed: the browser knows for
//! which site it started the process.
//!
//! - [`guard`]: what a site may have.
//! - [`fetch`]: the network.
//! - [`film`]: videos in windows of their own.
//! - [`paint`]: the pixels.
//! - [`calls`]: the network of WebRTC.
//! - [`engine`]: the life of a site's process; [`process`] is the browser's
//!   end of it.
//! - [`sites`]: which process a tab is in.
//! - [`live`]: cameras, microphones and shared displays.
//! - [`message`]: what they say to each other.
//! - [`wire`]: values as bytes; what cannot be is refused when it is read.
//! - [`types`]: the types of `lumen-common` in messages.

#![forbid(unsafe_code)]

pub mod calls;
pub mod engine;
pub mod fetch;
pub mod film;
pub mod frames;
pub mod guard;
pub mod keep;
pub mod live;
pub mod message;
pub mod paint;
#[cfg(windows)]
pub mod process;
mod pulse;
#[cfg(windows)]
pub mod sites;
pub mod tidy;
pub mod types;
pub mod wire;
pub mod workers;
