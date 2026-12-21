//! Web Audio: a real render graph (oscillators, buffers, filters, delay,
//! panners, analysers, automation) mixed into the process-wide WASAPI
//! stream, plus offline rendering and `decodeAudioData`.
//!
//! - [`graph`]: nodes, connections, automation and the 128-frame renderer
//! - [`param`]: `AudioParam` timeline (spec formulas)
//! - [`fft`]: analyser FFT/byte transforms
//! - [`decode`]: WAV in Rust, Ogg/WebM Vorbis (`lewton`) and Opus (Media
//!   Foundation's Opus MFT), MP3/AAC through Media Foundation
//! - [`engine`]: audio thread, mixer, device sink, context handles

pub mod decode;
#[cfg(windows)]
pub mod engine;
pub mod fft;
pub mod graph;
pub mod param;
