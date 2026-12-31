//! Safe wrappers around Media Foundation and WASAPI.
//!
//! This module is `lumen-media`'s only `unsafe` island (the crate is
//! `#![deny(unsafe_code)]`); every `unsafe` block is a direct COM/Win32 call
//! with plain arguments and the platform's documented ownership rules.

#![allow(unsafe_code)]

pub mod aac;
pub mod aes;
pub mod camera;
pub mod card;
pub mod com;
pub mod devices;
pub mod display;
pub mod encode;
pub mod h264;
pub mod loopback;
pub mod mf_audio;
pub mod mic;
pub mod nv12;
pub mod opus;
pub mod pdf;
pub mod store;
pub mod wasapi;

pub use aac::AacDecoder;
pub use com::mf_startup;
pub use h264::H264Decoder;
pub use opus::OpusDecoder;
pub use store::{StoreCodec, StoreDecoder};
pub use wasapi::{AudioError, AudioOut, enable_sound, is_audible};
