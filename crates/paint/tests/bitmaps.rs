//! Bitmaps and icons against the pixels Chromium 149 shows for them.
//!
//! `fixtures/bitmaps.bin` holds, one behind the other: the length of a name
//! and the name, the length (two bytes) of a file and the file, the width and
//! height it is shown with (0: it is an error), and the pixels of
//! `getImageData()`.

use lumen_common::image::ImageDecoder;
use lumen_paint::ImageCodec;

#[test]
fn bitmaps_look_like_in_chromium() {
    let mut rest = &include_bytes!("fixtures/bitmaps.bin")[..];
    let mut count = 0;
    let mut wrong = Vec::new();
    while let Some((&len, tail)) = rest.split_first() {
        let (name, tail) = tail.split_at(len.into());
        let name = std::str::from_utf8(name).expect("a name");
        let len = usize::from(u16::from_le_bytes([tail[0], tail[1]]));
        let (file, tail) = tail[2..].split_at(len);
        let (w, h) = (u32::from(tail[0]), u32::from(tail[1]));
        let (expected, tail) = tail[2..].split_at((w * h * 4) as usize);
        rest = tail;
        count += 1;
        let good = match ImageCodec::new().decode(file, None) {
            Err(_) => w == 0,
            Ok(image) => (image.width, image.height) == (w, h) && alike(&image.pixels, expected),
        };
        if !good {
            wrong.push(name);
        }
    }
    assert!(count > 100, "{count}");
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// `shown` is premultiplied, `read` was turned back to straight alpha.
fn alike(shown: &[u8], read: &[u8]) -> bool {
    shown
        .chunks_exact(4)
        .zip(read.chunks_exact(4))
        .all(|(s, r)| {
            let alpha = u32::from(r[3]);
            s[3] == r[3]
                && (0..3).all(|i| {
                    let value = (u32::from(r[i]) * alpha + 127) / 255;
                    u32::from(s[i]).abs_diff(value) <= 2
                })
        })
}
