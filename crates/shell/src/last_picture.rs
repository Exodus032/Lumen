//! What a tab showed when it was left. If it is discarded meanwhile, this
//! stands where the page will be until that is there again.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use lumen_common::display::{DisplayItem, DisplayList};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::msg::Frame;
use lumen_common::style::{Color, LengthPercentage, ObjectFit};

/// Good enough for a moment, a fifth of a megabyte.
const QUALITY: f32 = 0.75;
/// Larger windows are kept at half their size.
const MOST_PIXELS: usize = 5 << 20;
/// A page that is not as far as it was after this long shows as it is.
pub const PATIENCE: Duration = Duration::from_secs(3);

struct Kept {
    jpeg: Vec<u8>,
    /// In CSS px.
    size: Size,
    scroll: Point,
}

/// Made in the background: empty until then, and if that fails.
#[derive(Clone, Default)]
pub struct LastPicture(Arc<OnceLock<Kept>>);

impl std::fmt::Debug for LastPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bytes = self.0.get().map(|kept| kept.jpeg.len());
        f.debug_tuple("LastPicture").field(&bytes).finish()
    }
}

/// `0RGB` pixels as RGBA, each side `step` times smaller.
fn rgba(pixels: &[u32], width: usize, step: usize) -> (usize, usize, Vec<u8>) {
    let (w, h) = (width / step, pixels.len() / width / step);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let [b, g, r, _] = pixels[y * step * width + x * step].to_le_bytes();
            out.extend([r, g, b, 255]);
        }
    }
    (w, h, out)
}

impl LastPicture {
    /// Keep `pixels` (rows of `width`), which show the page at `scroll` with
    /// `scale` pixels to a CSS px.
    pub fn keep(&self, pixels: Vec<u32>, width: usize, scale: f32, scroll: Point) {
        if width == 0 || pixels.len() < width {
            return;
        }
        let to = self.clone();
        let run = move || {
            let size = Size::new(width as f32 / scale, (pixels.len() / width) as f32 / scale);
            let step = 1 + usize::from(pixels.len() > MOST_PIXELS);
            let (w, h, rgba) = rgba(&pixels, width, step);
            drop(pixels);
            let jpeg = lumen_paint::canvas::encode_jpeg(w as u32, h as u32, &rgba, QUALITY);
            if let Some(jpeg) = jpeg {
                let _ = to.0.set(Kept { jpeg, size, scroll });
            }
        };
        // (Without a thread there is no picture.)
        let _ = std::thread::Builder::new()
            .name("lumen-last-picture".to_owned())
            .spawn(run);
    }

    /// The picture as a frame, and where it is scrolled to.
    pub fn frame(&self) -> Option<(Frame, Point)> {
        let kept = self.0.get()?;
        let (width, height, pixels) = lumen_paint::own_jpeg(&kept.jpeg)?;
        let image = DecodedImage::raster(width, height, pixels);
        let document_size = Size::new(
            kept.scroll.x + kept.size.width,
            kept.scroll.y + kept.size.height,
        );
        let mut list = DisplayList::new(document_size, Color::WHITE);
        list.push(DisplayItem::Image {
            rect: Rect::new(
                kept.scroll.x,
                kept.scroll.y,
                kept.size.width,
                kept.size.height,
            ),
            image: Arc::new(image),
            fit: ObjectFit::Fill,
            position: (LengthPercentage::ZERO, LengthPercentage::ZERO),
            opacity: 1.0,
        });
        let frame = Frame {
            display_list: Arc::new(list),
            document_size,
            generation: 0,
        };
        Some((frame, kept.scroll))
    }

    #[cfg(test)]
    pub fn wait(&self) {
        while self.0.get().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_there_stands_where_it_was() {
        let picture = LastPicture::default();
        assert!(picture.frame().is_none());
        // Red above blue, two pixels to a CSS px.
        let pixels = (0..64 * 32).map(|i| if i < 64 * 16 { 0xFF_0000 } else { 0xFF });
        picture.keep(pixels.collect(), 64, 2.0, Point::new(0.0, 700.0));
        picture.wait();
        let (frame, scroll) = picture.frame().unwrap();
        assert_eq!(scroll, Point::new(0.0, 700.0));
        assert_eq!(frame.document_size, Size::new(32.0, 716.0));
        let [DisplayItem::Image { rect, image, .. }] = &frame.display_list.items[..] else {
            panic!("{frame:?}");
        };
        assert_eq!(*rect, Rect::new(0.0, 700.0, 32.0, 16.0));
        assert_eq!((image.width, image.height), (64, 32));
        let near = |at: usize, colour: [u8; 3]| {
            (0..3).all(|i| image.pixels[at * 4 + i].abs_diff(colour[i]) < 12)
        };
        assert!(near(64 * 4 + 5, [255, 0, 0]) && near(64 * 28 + 5, [0, 0, 255]));
    }
}
