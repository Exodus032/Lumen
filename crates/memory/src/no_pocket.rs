//! `pocket.rs` for other systems: no block is small.

use std::alloc::Layout;

pub fn class(_: usize, _: usize) -> Option<usize> {
    None
}

pub fn whole(_: usize) -> Layout {
    unreachable!("there are no classes")
}

pub fn start() {}

pub fn open() -> bool {
    false
}

pub fn close() {}

pub fn empty() {}

pub fn take(_: usize) -> Option<*mut u8> {
    None
}

pub fn put(_: usize, _: *mut u8) -> bool {
    false
}
