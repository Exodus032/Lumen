//! Client rects of a part of a text node (`Range.getClientRects()`).

use std::ops::Range;

use crate::dom::NodeId;
use crate::geom::{Point, Rect};
use crate::layout::{FragmentKind, GeometryTables, LayoutTree, TextFragment};

impl LayoutTree {
    /// The boxes of the source bytes `bytes` of text node `node`, one per
    /// line, in the coordinates of [`LayoutTree::document_rects`]. An empty
    /// range has one box without width where a caret would be.
    pub fn document_text_rects(
        &self,
        node: NodeId,
        bytes: Range<usize>,
        scroll: Point,
        geometry: &GeometryTables,
    ) -> Vec<Rect> {
        let mut out = Vec::new();
        for (i, f) in self.fragments.iter().enumerate() {
            let FragmentKind::Text(t) = &f.kind else {
                continue;
            };
            if f.node != Some(node) || t.glyphs.is_empty() {
                continue;
            }
            let Some((x0, x1)) = part(t, &f.rect, &bytes) else {
                continue;
            };
            // (Transforms of text boxes keep them upright.)
            let mut rect = self.painted_rect_in(i, geometry);
            if f.rect.width > 0.0 {
                let scale = rect.width / f.rect.width;
                rect.x += (x0 - f.rect.x) * scale;
                rect.width = (x1 - x0) * scale;
            }
            // The text's own height, whatever the line's.
            if t.turn == 0 && f.rect.height > 0.0 {
                let scale = rect.height / f.rect.height;
                rect.y += (t.baseline - t.metrics.ascent - f.rect.y) * scale;
                rect.height = (t.metrics.ascent + t.metrics.descent) * scale;
            }
            if self.viewport_fixed_in(i, geometry) {
                rect.x += scroll.x;
                rect.y += scroll.y;
            }
            out.push(rect);
            if bytes.is_empty() {
                break;
            }
        }
        out
    }
}

/// The horizontal extent of `bytes` in the fragment.
fn part(t: &TextFragment, rect: &Rect, bytes: &Range<usize>) -> Option<(f32, f32)> {
    let base = t.text_range.start;
    let at = |k: usize| base + usize::from(t.glyphs[k].cluster);
    // Where glyph `k` starts on the left, counted from the box's edges.
    let edge = |k: usize| match k {
        0 => rect.x,
        k => t.glyphs.get(k).map_or(rect.max_x(), |g| g.x),
    };
    let n = t.glyphs.len();
    let rtl = t.bidi_level % 2 == 1;
    if bytes.is_empty() {
        let b = bytes.start;
        if b < base || b > t.text_range.end {
            return None;
        }
        // Glyphs are in visual order: the caret is before the character,
        // on its right in right-to-left text.
        let x = if rtl {
            edge((0..n).rev().find(|&k| at(k) >= b).map_or(0, |k| k + 1))
        } else {
            edge((0..n).find(|&k| at(k) >= b).unwrap_or(n))
        };
        return Some((x, x));
    }
    if t.text_range.end <= bytes.start || base >= bytes.end {
        return None;
    }
    let inside = |k: &usize| bytes.contains(&at(*k));
    let first = (0..n).find(inside)?;
    let last = (0..n).rev().find(inside)?;
    Some((edge(first), edge(last + 1)))
}
