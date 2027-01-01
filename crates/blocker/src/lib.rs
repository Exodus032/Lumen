//! # lumen-blocker — adverts and trackers stay out
//!
//! The lists are EasyList and EasyPrivacy (<https://easylist.to/>). They are
//! no part of Lumen: the browser fetches them ([`store`]) and compiles them
//! ([`compile`]) into one file that is mapped, so they cost address space
//! and next to no memory. [`List`] answers what becomes of a request and
//! what a page hides; the network layer asks it before anything leaves, in
//! the browser's process.

mod compile;
mod file;
mod list;
pub mod names;
pub mod procedural;
pub mod regex;
pub mod rule;
mod scriptlets;
pub mod stand_in;
pub mod store;

pub use compile::{Counts, compile};
pub use list::{List, Verdict};
pub use store::Blocker;
