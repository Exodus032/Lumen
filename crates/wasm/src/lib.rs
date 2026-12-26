//! WebAssembly for Lumen: modules are validated as Chromium validates them
//! and compiled to machine code, large ones part by part as their functions
//! are called. Nothing of it exists before the first module.

#![deny(unsafe_code)]

mod body;
#[allow(unsafe_code)]
mod code;
mod engine;
#[allow(unsafe_code)]
mod heap;
mod module;
#[allow(unsafe_code)]
pub mod park;
mod scan;
mod split;

pub use engine::{MAX_STACK, Running, engine, spread};
pub use module::{Compiled, Embedder, Instance, improvements, validate};
pub use scan::{Export, Import, Invalid, Scan, Signature, features};
pub use {wasmparser, wasmtime};
