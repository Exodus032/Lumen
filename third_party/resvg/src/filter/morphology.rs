// Copyright 2020 the Resvg Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::ImageRefMut;
use rgb::RGBA8;
use usvg::filter::MorphologyOperator;

/// Applies a morphology filter.
///
/// `src` pixels should have a **premultiplied alpha**.
///
/// Lumen patch: rows first, then columns, each in time that does not depend on
/// the radius (it was pixels times the area of the box).
pub fn apply(operator: MorphologyOperator, rx: f32, ry: f32, src: ImageRefMut) {
    let rx = (rx.round() as u32).min(src.width - 1) as usize;
    let ry = (ry.round() as u32).min(src.height - 1) as usize;
    match operator {
        MorphologyOperator::Erode => both_ways(src, rx, ry, 255, u8::min),
        MorphologyOperator::Dilate => both_ways(src, rx, ry, 0, u8::max),
    }
}

fn both_ways(src: ImageRefMut, rx: usize, ry: usize, none: u8, pick: fn(u8, u8) -> u8) {
    let none = RGBA8::new(none, none, none, none);
    let pick = |a: RGBA8, b: RGBA8| {
        RGBA8::new(pick(a.r, b.r), pick(a.g, b.g), pick(a.b, b.b), pick(a.a, b.a))
    };
    let width = src.width as usize;
    let mut buffers = (Vec::new(), Vec::new());
    if rx > 0 {
        for row in src.data.chunks_exact_mut(width) {
            slide(row, rx, none, pick, &mut buffers);
        }
    }
    if ry > 0 {
        let mut column = Vec::with_capacity(src.height as usize);
        for x in 0..width {
            column.clear();
            column.extend(src.data.iter().skip(x).step_by(width));
            slide(&mut column, ry, none, pick, &mut buffers);
            let to = src.data.iter_mut().skip(x).step_by(width);
            to.zip(&column).for_each(|(to, from)| *to = *from);
        }
    }
}

/// Each pixel of `line` becomes what `pick` takes of those up to `r` away
/// (van Herk, Gil and Werman: of blocks as long as the window, everything up
/// to a pixel and everything from one on).
fn slide(
    line: &mut [RGBA8],
    r: usize,
    none: RGBA8,
    pick: impl Fn(RGBA8, RGBA8) -> RGBA8,
    (up_to, from): &mut (Vec<RGBA8>, Vec<RGBA8>),
) {
    let window = 2 * r + 1;
    up_to.clear();
    up_to.resize(r, none);
    up_to.extend_from_slice(line);
    up_to.resize(line.len() + 2 * r, none);
    from.clone_from(up_to);
    for i in 1..up_to.len() {
        if i % window != 0 {
            up_to[i] = pick(up_to[i], up_to[i - 1]);
        }
    }
    for i in (1..from.len()).rev() {
        if i % window != 0 {
            from[i - 1] = pick(from[i - 1], from[i]);
        }
    }
    for (i, p) in line.iter_mut().enumerate() {
        *p = pick(from[i], up_to[i + 2 * r]);
    }
}
