//! Direct3D 11. This module is `lumen-gpu`'s only `unsafe` island (the crate
//! is `#![deny(unsafe_code)]`): every `unsafe` block is a call of Windows with
//! arguments that were checked before.

#![allow(unsafe_code)]

mod device;
mod image;
mod own;
mod page;

pub use device::{adapter, full_screen_game};
pub use page::Page;
