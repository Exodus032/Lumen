//! # lumen-site — page engines in processes without rights
//!
//! Every site has a process of its own with the rights of a decoder: no
//! files, no network, no windows, no other processes. The browser process
//! does for it what needs rights, after checking that the site may have it.
//! What an engine says about itself is never believed: the browser knows for
//! which site it started the process.
//!
//! - [`wire`]: values as bytes; what cannot be is refused when it is read.
//! - [`types`]: the messages between engines and the window.

#![forbid(unsafe_code)]

pub mod types;
pub mod wire;
