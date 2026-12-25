//! AVIF (AV1 Image File Format 1.1 on HEIF and MIAF): still images, grids of
//! them, alpha, and sequences, which play like an animated WebP. The AV1 data
//! is decoded by `lumen-av1`.

mod boxes;
mod colour;
mod planes;

use std::sync::Arc;
use std::time::Duration;

use lumen_av1::{Decoder, Picture, Settings};
use lumen_common::Result;
use lumen_common::image::{AnimatedImage, AnimationFrame, DecodedImage, MAX_ANIMATION_BYTES};

use super::{check_dimensions, decode_err};
use boxes::{File, Item, Sequence};
use colour::Colours;
use planes::{Placement, Planes};

/// `ftyp` with one of the brands of the format.
pub(super) fn is_avif(bytes: &[u8]) -> bool {
    boxes::brands(bytes).is_some_and(|mut brands| brands.any(|b| b == b"avif" || b == b"avis"))
}

pub(super) fn decode_avif(bytes: &[u8]) -> Result<DecodedImage> {
    let bad = |what| decode_err("AVIF", what);
    let sequence = boxes::brands(bytes).and_then(|mut b| b.next()) == Some(b"avis");
    if sequence && let Some(sequence) = Sequence::parse(bytes).map_err(bad)? {
        return decode_sequence(&sequence);
    }
    let file = File::parse(bytes).map_err(bad)?;
    let item = file.primary().map_err(bad)?;
    let (width, height) = file.size(item).map_err(bad)?;
    check_dimensions(width, height)?;
    let placement = Placement::of(&file, item).map_err(bad)?;
    let colours = file.colours(item).map_err(bad)?;
    let alpha = file.alpha(item).map_err(bad)?;

    let picture = decode_item(&file, item)?;
    let alpha = match alpha {
        Some(alpha) => Some((
            decode_cells(&file, &alpha.cells, alpha.grid)?,
            alpha.premultiplied,
        )),
        None => None,
    };
    let alpha = alpha
        .as_ref()
        .map(|(planes, premultiplied)| (planes, *premultiplied));
    let (width, height) = placement.size();
    let pixels = planes::to_rgba(&picture, alpha, &colours, &placement)?;
    Ok(DecodedImage::raster(width, height, pixels))
}

/// The size a still image will have; `None` for sequences and damaged files.
pub(super) fn still_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if boxes::brands(bytes)?.next() == Some(b"avis") {
        return None;
    }
    let file = File::parse(bytes).ok()?;
    let item = file.primary().ok()?;
    let (width, height) = file.size(item).ok()?;
    check_dimensions(width, height).ok()?;
    Some(Placement::of(&file, item).ok()?.size())
}

/// An image item: one picture, or a grid of them.
fn decode_item(file: &File<'_>, item: &Item) -> Result<Planes> {
    let grid = file.grid(item).map_err(|e| decode_err("AVIF", e))?;
    let cells = match grid {
        Some(_) => file.cells(item),
        None => vec![item],
    };
    decode_cells(file, &cells, grid)
}

fn decode_cells(file: &File<'_>, cells: &[&Item], grid: Option<boxes::Grid>) -> Result<Planes> {
    let bad = |what| decode_err("AVIF", what);
    let Some(grid) = grid else {
        let item = cells.first().ok_or_else(|| bad("no image".to_owned()))?;
        return decode_still(file, item, &mut None).map(|picture| Planes::Whole(Box::new(picture)));
    };
    check_dimensions(grid.width, grid.height)?;
    let first = cells
        .first()
        .ok_or_else(|| bad("an empty grid".to_owned()))?;
    let tile = file.size(first).map_err(bad)?;
    grid.check(cells.len(), tile).map_err(bad)?;
    let mut decoder = None;
    let mut out = None;
    for (index, cell) in cells.iter().enumerate() {
        if file.size(cell).map_err(bad)? != tile {
            return Err(bad("cells of different sizes".to_owned()));
        }
        let picture = decode_still(file, cell, &mut decoder)?;
        let out = out.get_or_insert_with(|| planes::Grid::new(&grid, &picture));
        let index = index as u32;
        let at = (index % grid.columns * tile.0, index / grid.columns * tile.1);
        out.put(&picture, at).map_err(bad)?;
    }
    out.map(Planes::Grid)
        .ok_or_else(|| bad("an empty grid".to_owned()))
}

/// One coded image, with `decoder` if it is there and the item needs no other.
fn decode_still(file: &File<'_>, item: &Item, decoder: &mut Option<Decoder>) -> Result<Picture> {
    let bad = |what| decode_err("AVIF", what);
    let size = file.size(item).map_err(bad)?;
    check_dimensions(size.0, size.1)?;
    let choice = file.layers(item).map_err(bad)?;
    let mut own = None;
    let decoder = match decoder {
        Some(decoder) if choice.plain() => decoder,
        slot => {
            let slot = if choice.plain() { slot } else { &mut own };
            slot.insert(Decoder::new(&Settings {
                max_pixels: size.0 * size.1,
                operating_point: choice.operating_point,
                all_layers: choice.layer.is_some(),
            })?)
        }
    };
    decoder.push(&file.data(item).map_err(bad)?, 0, 0)?;
    let mut found = None;
    while let Some(picture) = decoder.pull()? {
        if choice.layer.is_none_or(|layer| layer == picture.layer) {
            found = found.or(Some(picture));
        }
    }
    let picture = found.ok_or_else(|| bad("no picture".to_owned()))?;
    if (picture.width, picture.height) != size {
        return Err(bad(format!(
            "a picture of {}x{} instead of {}x{}",
            picture.width, picture.height, size.0, size.1
        )));
    }
    Ok(picture)
}

/// The frames of a sequence if they fit [`MAX_ANIMATION_BYTES`], else the
/// first one.
fn decode_sequence(sequence: &Sequence<'_>) -> Result<DecodedImage> {
    let bad = |what: &str| decode_err("AVIF", what);
    let (width, height) = sequence.colour.size;
    check_dimensions(width, height)?;
    let open = || {
        Decoder::new(&Settings {
            max_pixels: width * height,
            operating_point: 0,
            all_layers: false,
        })
    };
    let mut colour = open()?;
    let mut alpha = match &sequence.alpha {
        Some(track) if track.size != (width, height) => return Err(bad("alpha of another size")),
        Some(track) => Some((open()?, track)),
        None => None,
    };
    let canvas = width as usize * height as usize * 4;
    let count = sequence.colour.samples.len();
    let plays = count > 1 && (canvas + 64) * count + 2 * canvas <= MAX_ANIMATION_BYTES;
    let mut frames = Vec::new();
    for (index, sample) in sequence.colour.samples.iter().enumerate() {
        colour.push(sample.data, 0, 0)?;
        let mut picture = colour.pull()?;
        while let Some(newer) = colour.pull()? {
            picture = Some(newer);
        }
        let mut opacity = None;
        if let Some((decoder, track)) = &mut alpha {
            let sample = track.samples.get(index).ok_or_else(|| bad("no alpha"))?;
            decoder.push(sample.data, 0, 0)?;
            while let Some(newer) = decoder.pull()? {
                opacity = Some(newer);
            }
        }
        // (Nothing to show yet.)
        let Some(picture) = picture else {
            continue;
        };
        let fits = |p: &Picture| (p.width, p.height) == (width, height);
        if !fits(&picture) || !opacity.as_ref().is_none_or(fits) {
            return Err(bad("a frame of another size"));
        }
        let opacity = opacity.map(|picture| Planes::Whole(Box::new(picture)));
        let pixels = planes::to_rgba(
            &Planes::Whole(Box::new(picture)),
            opacity
                .as_ref()
                .map(|planes| (planes, sequence.premultiplied)),
            &sequence.colour.colours,
            &Placement::plain(width, height),
        )?;
        if !plays {
            return Ok(DecodedImage::raster(width, height, pixels));
        }
        // Browsers show a <= 10 ms frame for 100 ms.
        let delay = Some(sample.delay).filter(|d| *d > Duration::from_millis(10));
        let delay = delay.unwrap_or(Duration::from_millis(100));
        frames.push(AnimationFrame::replacement(width, height, pixels, delay));
    }
    let first = frames
        .first()
        .ok_or_else(|| bad("no frames"))?
        .pixels
        .clone();
    let mut image = DecodedImage::raster(width, height, first);
    if frames.len() > 1 {
        image.animation = AnimatedImage::new(width, height, frames, sequence.plays).map(Arc::new);
    }
    Ok(image)
}
