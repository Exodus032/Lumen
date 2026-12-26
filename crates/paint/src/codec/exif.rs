//! What the orientation a camera states does to a picture's size.

pub(super) use lumen_common::image::orientation;

/// The size of a stored picture once it is turned.
pub(super) fn turned((width, height): (u32, u32), to: u8) -> (u32, u32) {
    if to >= 5 {
        (height, width)
    } else {
        (width, height)
    }
}
