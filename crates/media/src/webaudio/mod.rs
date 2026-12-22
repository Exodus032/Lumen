//! Web Audio: a real render graph (oscillators, buffers, filters, delay,
//! panners, analysers, automation) mixed into the process-wide WASAPI
//! stream, plus offline rendering and `decodeAudioData`.
//!
//! - [`graph`]: nodes, connections and the 128-frame renderer
//! - [`bus`]: channels of a quantum and the up-/down-mixing rules
//! - [`param`]: `AudioParam` timeline
//! - [`wave`], [`source`], [`filter`], [`delay`], [`compressor`],
//!   [`convolver`], [`panner`], [`shaper`]: the nodes' signal processing
//! - [`fft`]: FFTs and the analyser's transforms
//! - [`decode`]: WAV in Rust, Ogg/WebM Vorbis (`lewton`) and Opus (Media
//!   Foundation's Opus MFT), MP3/AAC through Media Foundation
//! - [`engine`]: audio thread, mixer, device sink, context handles

pub mod bus;
mod compressor;
pub mod convolver;
pub mod decode;
pub mod delay;
#[cfg(windows)]
pub mod engine;
pub mod fft;
mod filter;
pub mod graph;
pub mod panner;
pub mod param;
mod shaper;
mod source;
pub mod wave;
