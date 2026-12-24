//! The wrapper around rav1d.

use lumen_av1::{Decoder, Layout, Settings};

/// A 64x64 picture.
const RED: &[u8] = include_bytes!("../../paint/tests/fixtures/red.obu");

fn decoder(max_pixels: u32) -> Decoder {
    Decoder::new(&Settings {
        max_pixels,
        operating_point: 0,
        all_layers: false,
    })
    .expect("opens")
}

#[test]
fn a_picture_has_its_planes() {
    let mut decoder = decoder(64 * 64);
    decoder.push(RED, 7, 3).expect("decodes");
    let picture = decoder.pull().expect("decodes").expect("a picture");
    assert!(decoder.pull().expect("nothing more").is_none());
    assert_eq!((picture.width, picture.height, picture.depth), (64, 64, 8));
    assert_eq!(
        (picture.layout, picture.time, picture.duration),
        (Layout::Yuv420, 7, 3)
    );
    // It outlives its decoder.
    drop(decoder);
    for (index, value) in [81u8, 90, 240].into_iter().enumerate() {
        let plane = picture.plane(index).expect("a plane");
        let side = if index == 0 { 64 } else { 32 };
        let row = &plane.row(side - 1)[..side as usize];
        assert!(
            row.iter().all(|v| v.abs_diff(value) <= 1),
            "{index}: {row:?}"
        );
    }
    assert!(picture.plane(3).is_none());
}

#[test]
fn larger_pictures_than_allowed_are_refused() {
    let mut decoder = decoder(64 * 64 - 1);
    let refused = decoder.push(RED, 0, 0).is_err() || decoder.pull().is_err();
    assert!(refused);
}

/// An error leaves the decoder usable: the next keyframe decodes.
#[test]
fn damaged_data_does_not_stop_the_decoder() {
    let mut decoder = decoder(1 << 20);
    for at in 2..RED.len() {
        for bit in 0..8 {
            let mut bytes = RED.to_vec();
            bytes[at] ^= 1 << bit;
            let _ = decoder.push(&bytes, 0, 0);
            while let Ok(Some(_)) = decoder.pull() {}
        }
        decoder.flush();
        decoder.push(RED, 0, 0).expect("decodes");
        assert!(decoder.pull().expect("decodes").is_some(), "after {at}");
    }
}
