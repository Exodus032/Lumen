//! The `MATH` table of a font (OpenType): what formulas are laid out with.
//! The table comes from the web too: every offset in it is checked.

/// The constants of the table, by their place in it. Those up to
/// `DisplayOperatorMinHeight` and the last are plain numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MathConstant {
    ScriptPercentScaleDown = 0,
    ScriptScriptPercentScaleDown = 1,
    DisplayOperatorMinHeight = 3,
    AxisHeight = 5,
    AccentBaseHeight = 6,
    SubscriptShiftDown = 8,
    SubscriptTopMax = 9,
    SubscriptBaselineDropMin = 10,
    SuperscriptShiftUp = 11,
    SuperscriptShiftUpCramped = 12,
    SuperscriptBottomMin = 13,
    SuperscriptBaselineDropMax = 14,
    SubSuperscriptGapMin = 15,
    SuperscriptBottomMaxWithSubscript = 16,
    SpaceAfterScript = 17,
    UpperLimitGapMin = 18,
    UpperLimitBaselineRiseMin = 19,
    LowerLimitGapMin = 20,
    LowerLimitBaselineDropMin = 21,
    StackTopShiftUp = 22,
    StackTopDisplayStyleShiftUp = 23,
    StackBottomShiftDown = 24,
    StackBottomDisplayStyleShiftDown = 25,
    StackGapMin = 26,
    StackDisplayStyleGapMin = 27,
    StretchStackTopShiftUp = 28,
    StretchStackBottomShiftDown = 29,
    StretchStackGapAboveMin = 30,
    StretchStackGapBelowMin = 31,
    FractionNumeratorShiftUp = 32,
    FractionNumeratorDisplayStyleShiftUp = 33,
    FractionDenominatorShiftDown = 34,
    FractionDenominatorDisplayStyleShiftDown = 35,
    FractionNumeratorGapMin = 36,
    FractionNumDisplayStyleGapMin = 37,
    FractionRuleThickness = 38,
    FractionDenominatorGapMin = 39,
    FractionDenomDisplayStyleGapMin = 40,
    OverbarVerticalGap = 43,
    OverbarExtraAscender = 45,
    UnderbarVerticalGap = 46,
    UnderbarExtraDescender = 48,
    RadicalVerticalGap = 49,
    RadicalDisplayStyleVerticalGap = 50,
    RadicalRuleThickness = 51,
    RadicalExtraAscender = 52,
    RadicalKernBeforeDegree = 53,
    RadicalKernAfterDegree = 54,
    RadicalDegreeBottomRaisePercent = 55,
}

/// A piece of a glyph put together, in font units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MathPart {
    pub glyph: u16,
    pub start_connector: u16,
    pub end_connector: u16,
    pub full_advance: u16,
    /// It may be repeated or left out.
    pub extender: bool,
}

/// A font's `MATH` table.
#[derive(Clone, Debug)]
pub struct MathFont {
    table: Box<[u8]>,
    pub units_per_em: f32,
}

/// Most pieces or variants of one glyph that are looked at.
const MAX_RECORDS: usize = 64;

impl MathFont {
    /// `None` if `table` is no `MATH` table.
    pub fn new(table: &[u8], units_per_em: u16) -> Option<MathFont> {
        let font = MathFont {
            table: table.into(),
            units_per_em: f32::from(units_per_em.max(1)),
        };
        (font.u16(0)? == 1 && font.child(0, 4).is_some()).then_some(font)
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let bytes = self.table.get(at..at.checked_add(2)?)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn i16(&self, at: usize) -> Option<i16> {
        self.u16(at).map(u16::cast_signed)
    }

    /// The table whose offset from `base` is at `base + field`.
    fn child(&self, base: usize, field: usize) -> Option<usize> {
        match self.u16(base + field)? {
            0 => None,
            offset => Some(base + usize::from(offset)),
        }
    }

    /// A constant in font units (percentages as they are).
    pub fn constant(&self, which: MathConstant) -> f32 {
        let value = || {
            let base = self.child(0, 4)?;
            let i = which as usize;
            Some(match i {
                0 | 1 => f32::from(self.i16(base + 2 * i)?),
                2 | 3 => f32::from(self.u16(base + 2 * i)?),
                _ => f32::from(self.i16(base + 8 + 4 * (i - 4))?),
            })
        };
        value().unwrap_or(0.0)
    }

    /// The place of `glyph` in the coverage table at `at`.
    fn covered(&self, at: usize, glyph: u16) -> Option<usize> {
        let count = usize::from(self.u16(at + 2)?);
        let (mut low, mut high) = (0, count);
        let ranges = match self.u16(at)? {
            1 => false,
            2 => true,
            _ => return None,
        };
        while low < high {
            let mid = (low + high) / 2;
            let (first, last) = if ranges {
                let r = at + 4 + 6 * mid;
                (self.u16(r)?, self.u16(r + 2)?)
            } else {
                let g = self.u16(at + 4 + 2 * mid)?;
                (g, g)
            };
            if glyph < first {
                high = mid;
            } else if glyph > last {
                low = mid + 1;
            } else if ranges {
                let start = self.u16(at + 4 + 6 * mid + 4)?;
                return Some(usize::from(start) + usize::from(glyph - first));
            } else {
                return Some(mid);
            }
        }
        None
    }

    /// How far a slanted glyph leans over its advance.
    pub fn italic_correction(&self, glyph: u16) -> f32 {
        let value = || {
            let info = self.child(self.child(0, 6)?, 0)?;
            let i = self.covered(self.child(info, 0)?, glyph)?;
            (i < usize::from(self.u16(info + 2)?)).then(|| self.i16(info + 4 + 4 * i))?
        };
        value().map_or(0.0, f32::from)
    }

    fn construction(&self, glyph: u16, vertical: bool) -> Option<usize> {
        let variants = self.child(0, 8)?;
        let coverage = self.child(variants, if vertical { 2 } else { 4 })?;
        let i = self.covered(coverage, glyph)?;
        let down = usize::from(self.u16(variants + 6)?);
        let across = usize::from(self.u16(variants + 8)?);
        let (first, count) = if vertical { (0, down) } else { (down, across) };
        if i >= count {
            return None;
        }
        self.child(variants, 10 + 2 * (first + i))
    }

    /// The glyphs for larger sizes of `glyph`, small to large.
    pub fn variants(&self, glyph: u16, vertical: bool) -> Vec<u16> {
        let list = || -> Option<Vec<u16>> {
            let at = self.construction(glyph, vertical)?;
            let count = usize::from(self.u16(at + 2)?).min(MAX_RECORDS);
            (0..count).map(|i| self.u16(at + 4 + 4 * i)).collect()
        };
        list().unwrap_or_default()
    }

    /// The pieces `glyph` is put together from at any size: from the bottom
    /// up, or from the left.
    pub fn assembly(&self, glyph: u16, vertical: bool) -> Vec<MathPart> {
        let list = || -> Option<Vec<MathPart>> {
            let at = self.child(self.construction(glyph, vertical)?, 0)?;
            let count = usize::from(self.u16(at + 4)?).min(MAX_RECORDS);
            (0..count)
                .map(|i| {
                    let p = at + 6 + 10 * i;
                    Some(MathPart {
                        glyph: self.u16(p)?,
                        start_connector: self.u16(p + 2)?,
                        end_connector: self.u16(p + 4)?,
                        full_advance: self.u16(p + 6)?,
                        extender: self.u16(p + 8)? & 1 != 0,
                    })
                })
                .collect()
        };
        list().unwrap_or_default()
    }

    /// How much pieces next to each other overlap at least.
    pub fn min_overlap(&self) -> f32 {
        self.child(0, 8)
            .and_then(|v| self.u16(v))
            .map_or(0.0, f32::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table with the constant 5 (axis) = 500, glyph 7 leaning by 30 and
    /// growing down through 8 and out of the pieces 9 and 10.
    fn table() -> Vec<u8> {
        let mut words: Vec<u16> = vec![1, 0, 10, 10 + 214, 10 + 214 + 24];
        let mut constants = vec![0_u16; 107];
        constants[4 + 2] = 500;
        words.extend(constants);
        // Glyph info, italics, coverage.
        words.extend([8, 0, 0, 0, 8, 1, 30, 0, 1, 1, 7, 0]);
        // Variants, coverage, construction, assembly.
        words.extend([20, 12, 0, 1, 0, 18, 1, 1, 7]);
        words.extend([12, 2, 7, 900, 8, 1500]);
        words.extend([0, 0, 2, 9, 0, 40, 600, 0, 10, 40, 40, 300, 1]);
        words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    #[test]
    fn the_table_is_read() {
        let font = MathFont::new(&table(), 1000).unwrap();
        assert_eq!(font.constant(MathConstant::AxisHeight), 500.0);
        assert_eq!(font.italic_correction(7), 30.0);
        assert_eq!(font.italic_correction(8), 0.0);
        assert_eq!(font.variants(7, true), [7, 8]);
        assert!(font.variants(7, false).is_empty());
        let parts = font.assembly(7, true);
        assert_eq!(
            parts
                .iter()
                .map(|p| (p.glyph, p.extender))
                .collect::<Vec<_>>(),
            [(9, false), (10, true)]
        );
        assert_eq!(font.min_overlap(), 20.0);
    }

    #[test]
    fn damaged_tables_are_survived() {
        let good = table();
        for at in 0..good.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                for end in [bad.len(), at] {
                    let Some(font) = MathFont::new(&bad[..end], 1000) else {
                        continue;
                    };
                    for glyph in [0, 7, u16::MAX] {
                        font.italic_correction(glyph);
                        for vertical in [false, true] {
                            font.variants(glyph, vertical);
                            font.assembly(glyph, vertical);
                        }
                    }
                    font.constant(MathConstant::RadicalDegreeBottomRaisePercent);
                    font.min_overlap();
                }
            }
        }
    }
}
