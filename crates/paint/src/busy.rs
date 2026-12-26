//! The block that goes to and fro in an indeterminate `<progress>`, as an
//! animated image: whoever shows it asks for its next frame by itself.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use lumen_common::image::{AnimatedImage, AnimationFrame, DecodedImage, ImageRef};
use lumen_common::style::Color;

/// Chrome's: the block is a fifth of the bar and there and back again after
/// 20 steps.
const PARTS: f32 = 5.0;
const STEPS: u32 = 20;
const STEP: Duration = Duration::from_millis(125);
/// Widest image; wider bars stretch it.
const MAX_WIDTH: f32 = 600.0;
const MAX_HEIGHT: f32 = 60.0;

type Key = (u32, u32, Color);
/// The ones on show: rebuilt display lists go on where theirs were.
static SHOWN: Mutex<Vec<(Key, Weak<DecodedImage>)>> = Mutex::new(Vec::new());

/// Where the block is in a bar of `width` px.
fn at_step(width: u32, step: u32) -> (usize, usize) {
    let part = width as f32 / PARTS;
    let at = step as f32 / STEPS as f32;
    let way = if at < 0.5 { at * 2.0 } else { (1.0 - at) * 2.0 };
    let from = ((width as f32 - part) * way).round() as usize;
    (from, (from + part.round() as usize).min(width as usize))
}

/// How much of pixel `at` the block from `from` to `to` covers, with ends of
/// radius `r`.
fn coverage(at: (usize, usize), (from, to): (usize, usize), r: f32) -> f32 {
    let (x, y) = (at.0 as f32 + 0.5, at.1 as f32 + 0.5);
    let (left, right) = (from as f32 + r, to as f32 - r);
    let across = if left < right {
        x - x.clamp(left, right)
    } else {
        x - (left + right) / 2.0
    };
    (r + 0.5 - across.hypot(y - r)).clamp(0.0, 1.0)
}

/// The block in a bar of `width` × `height`.
pub(crate) fn block(width: f32, height: f32, color: Color) -> Option<ImageRef> {
    if !(width >= 1.0 && height >= 1.0) {
        return None;
    }
    let w = width.min(MAX_WIDTH).round() as u32;
    let h = height.min(MAX_HEIGHT).round() as u32;
    let key = (w, h, color);
    let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    shown.retain(|(_, image)| image.strong_count() > 0);
    if let Some(image) = shown
        .iter()
        .find(|(k, _)| *k == key)
        .and_then(|(_, image)| image.upgrade())
    {
        return Some(image);
    }
    let alpha = u32::from(color.a);
    let [r, g, b] = [color.r, color.g, color.b].map(|v| (u32::from(v) * alpha / 255) as u8);
    let frames: Vec<AnimationFrame> = (0..STEPS)
        .map(|step| {
            let (from, to) = at_step(w, step);
            let mut pixels = vec![0; w as usize * h as usize * 4];
            for (y, row) in pixels.chunks_exact_mut(w as usize * 4).enumerate() {
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let cover = coverage((x, y), (from, to), h as f32 / 2.0);
                    *px = [r, g, b, color.a].map(|v| (f32::from(v) * cover).round() as u8);
                }
            }
            AnimationFrame::replacement(w, h, pixels, STEP)
        })
        .collect();
    let mut image = DecodedImage::raster(w, h, frames[0].pixels.clone());
    image.animation = Some(Arc::new(AnimatedImage::new(w, h, frames, 0)?));
    let image = Arc::new(image);
    shown.push((key, Arc::downgrade(&image)));
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_goes_there_and_back() {
        let red = Color::rgb(255, 0, 0);
        let image = block(100.0, 8.0, red).unwrap();
        assert!(Arc::ptr_eq(&image, &block(100.0, 8.0, red).unwrap()));
        let steps = [0, 5, 10, 15].map(|s| at_step(100, s));
        assert_eq!(steps, [(0, 20), (40, 60), (80, 100), (40, 60)]);
    }
}
