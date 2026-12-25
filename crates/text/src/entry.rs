//! Compact form of a shaped run for the shape cache.
//!
//! A [`ShapedGlyph`] is 24 bytes and a [`BreakOpportunity`] 16; cached, a
//! glyph takes 12 bytes (the face is stored once per run of glyphs from the
//! same face, offsets only for the rare glyphs that have one) and a break 4.
//! Together with storing the entry boxed (the cache's hash table then holds
//! a pointer instead of the whole entry), a typical Wikipedia run (23
//! glyphs) costs ≈ 540 instead of ≈ 910 accounted bytes, so a long article's
//! text fits the budget (PLAN.md §10.8 P4-NetText, numbers at
//! [`crate::SHAPE_CACHE_BUDGET`]). Unpacking restores equal values (a
//! `-0.0` offset, which the shaper emits for most glyphs, comes back as
//! `+0.0`).

use std::mem::size_of;
use std::sync::Arc;

use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{
    BreakOpportunity, FontDescriptor, FontKey, FontMetrics, FontScope, FontScript, FontSettings,
    ShapedGlyph, ShapedText,
};

/// The per-glyph part of a [`ShapedGlyph`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct PackedGlyph {
    x_advance: f32,
    cluster: u32,
    glyph_id: u16,
}

/// One cached shaping result; the full key is stored to reject hash
/// collisions.
pub(crate) struct ShapeEntry {
    text: Box<str>,
    families: Arc<[FontFamily]>,
    size_bits: u32,
    weight: FontWeight,
    style: FontStyle,
    scope: FontScope,
    script: FontScript,
    settings: Option<Arc<FontSettings>>,
    spaced: bool,
    direction: Direction,
    /// Shaped word by word.
    pub(crate) words: bool,
    width: f32,
    metrics: FontMetrics,
    glyphs: Box<[PackedGlyph]>,
    /// `(index of the first glyph, face)` per run of glyphs from one face.
    fonts: Box<[(u32, FontKey)]>,
    /// `(glyph index, x_offset, y_offset)` of the glyphs with a non-zero
    /// offset.
    offsets: Box<[(u32, f32, f32)]>,
    /// `offset << 1 | mandatory`.
    breaks: Box<[u32]>,
}

impl ShapeEntry {
    /// Packs `shaped`, or `None` when the run is too long to index with
    /// 31 bits (never the case for runs that fit the cache budget).
    pub(crate) fn new(
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
        shaped: &ShapedText,
    ) -> Option<ShapeEntry> {
        if text.len() >= 1 << 31 || shaped.glyphs.len() >= 1 << 31 {
            return None;
        }
        let mut fonts: Vec<(u32, FontKey)> = Vec::new();
        let mut offsets = Vec::new();
        let glyphs = shaped
            .glyphs
            .iter()
            .zip(0u32..)
            .map(|(g, i)| {
                if fonts.last().is_none_or(|&(_, key)| key != g.font) {
                    fonts.push((i, g.font));
                }
                if g.x_offset != 0.0 || g.y_offset != 0.0 {
                    offsets.push((i, g.x_offset, g.y_offset));
                }
                PackedGlyph {
                    x_advance: g.x_advance,
                    cluster: g.cluster,
                    glyph_id: g.glyph_id,
                }
            })
            .collect();
        let breaks = shaped
            .breaks
            .iter()
            .map(|b| u32::try_from(b.offset).map(|o| o << 1 | u32::from(b.mandatory)))
            .collect::<Result<_, _>>()
            .ok()?;
        Some(ShapeEntry {
            text: text.into(),
            families: Arc::clone(&font.families),
            size_bits: font.size.to_bits(),
            weight: font.weight,
            style: font.style,
            scope: font.scope,
            script: font.script,
            settings: font.settings.clone(),
            spaced: font.spaced,
            direction,
            words: false,
            width: shaped.width,
            metrics: shaped.metrics,
            glyphs,
            fonts: fonts.into(),
            offsets: offsets.into(),
            breaks,
        })
    }

    /// The scope of the descriptor the run was shaped with.
    pub(crate) fn scope(&self) -> FontScope {
        self.scope
    }

    pub(crate) fn matches(&self, text: &str, font: &FontDescriptor, direction: Direction) -> bool {
        &*self.text == text
            && self.direction == direction
            && self.scope == font.scope
            && self.script == font.script
            && self.settings == font.settings
            && self.spaced == font.spaced
            && self.size_bits == font.size.to_bits()
            && self.weight == font.weight
            && self.style == font.style
            && self.families == font.families
    }

    /// Heap bytes of the boxed entry: the box itself (plus an allocator
    /// header estimate) and every slice it owns.
    pub(crate) fn boxed_bytes(&self) -> usize {
        size_of::<ShapeEntry>()
            + 16
            + self.text.len()
            + size_of_val(&*self.glyphs)
            + size_of_val(&*self.fonts)
            + size_of_val(&*self.offsets)
            + size_of_val(&*self.breaks)
    }

    /// The shaping result as it was packed (equal, see the module docs).
    pub(crate) fn unpack(&self) -> ShapedText {
        let mut fonts = self.fonts.iter().peekable();
        let mut offsets = self.offsets.iter().peekable();
        let mut font = FontKey(0);
        let glyphs = self
            .glyphs
            .iter()
            .zip(0u32..)
            .map(|(g, i)| {
                if let Some(&(_, key)) = fonts.next_if(|&&(start, _)| start == i) {
                    font = key;
                }
                let (x_offset, y_offset) = offsets
                    .next_if(|&&(at, _, _)| at == i)
                    .map_or((0.0, 0.0), |&(_, x, y)| (x, y));
                ShapedGlyph {
                    font,
                    glyph_id: g.glyph_id,
                    cluster: g.cluster,
                    x_advance: g.x_advance,
                    x_offset,
                    y_offset,
                }
            })
            .collect();
        let breaks = self
            .breaks
            .iter()
            .map(|&b| BreakOpportunity {
                offset: (b >> 1) as usize,
                mandatory: b & 1 != 0,
            })
            .collect();
        ShapedText {
            glyphs,
            width: self.width,
            metrics: self.metrics,
            breaks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(font: u32, glyph_id: u16, cluster: u32, offsets: (f32, f32)) -> ShapedGlyph {
        ShapedGlyph {
            font: FontKey(font),
            glyph_id,
            cluster,
            x_advance: 7.25 + f32::from(glyph_id),
            x_offset: offsets.0,
            y_offset: offsets.1,
        }
    }

    fn font() -> FontDescriptor {
        FontDescriptor {
            families: Arc::from([FontFamily::SansSerif]),
            size: 13.5,
            weight: FontWeight(700),
            style: FontStyle::Italic,
            scope: FontScope(7),
            script: Default::default(),
            settings: None,
            spaced: false,
        }
    }

    #[test]
    fn round_trip_is_exact() {
        let shaped = ShapedText {
            glyphs: vec![
                glyph(3, 10, 0, (0.0, 0.0)),
                glyph(3, 11, 1, (-0.0, 0.0)),
                glyph(5, 12, 2, (1.5, -2.0)),
                glyph(5, 13, 2, (0.0, 0.0)),
                glyph(3, 14, 6, (0.0, 0.25)),
                glyph(u32::MAX, 0, 7, (0.0, 0.0)),
            ],
            width: 123.5,
            metrics: FontMetrics {
                ascent: 12.0,
                descent: 3.0,
                line_gap: 0.5,
                x_height: 6.0,
                cap_height: 8.0,
                underline_offset: 1.0,
                underline_thickness: 0.75,
            },
            breaks: vec![
                BreakOpportunity {
                    offset: 2,
                    mandatory: false,
                },
                BreakOpportunity {
                    offset: 8,
                    mandatory: true,
                },
            ],
        };
        let entry = ShapeEntry::new("a\u{301}b x\ny", &font(), Direction::Rtl, &shaped).unwrap();
        assert_eq!(entry.fonts.len(), 4);
        assert_eq!(entry.offsets.len(), 2, "±0.0 offsets are not stored");
        assert_eq!(entry.unpack(), shaped);
        assert!(entry.matches("a\u{301}b x\ny", &font(), Direction::Rtl));
        assert!(!entry.matches("a\u{301}b x\ny", &font(), Direction::Ltr));
        // Packed: 12 bytes per glyph and 4 per break instead of 24 and 16.
        let text_len = "a\u{301}b x\ny".len();
        assert_eq!(
            entry.boxed_bytes(),
            size_of::<ShapeEntry>() + 16 + text_len + 6 * 12 + 4 * 8 + 2 * 12 + 2 * 4
        );
    }

    #[test]
    fn empty_run() {
        let shaped = ShapedText::default();
        let entry = ShapeEntry::new("", &font(), Direction::Ltr, &shaped).unwrap();
        assert_eq!(entry.unpack(), shaped);
    }
}
