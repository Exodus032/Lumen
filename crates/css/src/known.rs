//! Equal computed styles share one allocation.

use std::hash::Hasher;
use std::sync::Arc;

use lumen_common::hash::{QuickHasher, QuickMap};
use lumen_common::style::{Color, ComputedStyle, LengthPercentage, LengthPercentageAuto};

/// The styles in use, by what they mostly differ in: elements that different
/// rules give the same style share one. (Of the 600 to 1,000 styles of a
/// large page 40 to 400 are different ones.)
#[derive(Default)]
pub(crate) struct KnownStyles {
    styles: QuickMap<u64, Arc<ComputedStyle>>,
    /// Drop those no element has any more when there are as many as this.
    full: usize,
}

/// So many styles with the same key are told apart.
const PLACES: u64 = 4;

impl KnownStyles {
    pub fn share(&mut self, style: ComputedStyle) -> Arc<ComputedStyle> {
        if self.styles.len() >= self.full {
            self.styles.retain(|_, s| Arc::strong_count(s) > 1);
            self.full = 2 * self.styles.len() + 64;
        }
        let first = digest(&style);
        let mut free = first;
        for key in (0..PLACES).map(|i| first.wrapping_add(i)) {
            match self.styles.get(&key) {
                Some(known) if **known == style => return known.clone(),
                Some(_) => {}
                None => {
                    free = key;
                    break;
                }
            }
        }
        let new = Arc::new(style);
        self.styles.insert(free, new.clone());
        new
    }
}

/// A key for `s` made of the properties in which styles differ most.
fn digest(s: &ComputedStyle) -> u64 {
    let auto = |v: LengthPercentageAuto| match v {
        LengthPercentageAuto::Px(v) => v.to_bits(),
        LengthPercentageAuto::Percent(v) => !v.to_bits(),
        LengthPercentageAuto::Auto => 1,
        _ => 2,
    };
    let length = |v: LengthPercentage| match v {
        LengthPercentage::Px(v) => v.to_bits(),
        LengthPercentage::Percent(v) => !v.to_bits(),
        LengthPercentage::Calc(_) => 2,
    };
    let color = |c: Color| u32::from_le_bytes([c.r, c.g, c.b, c.a]);
    let (m, p, i) = (&s.margin, &s.padding, &s.inset);
    let mut h = QuickHasher::default();
    for v in [
        s.display as u32 | (s.position as u32) << 8 | (s.float as u32) << 16,
        s.font_size.to_bits(),
        color(s.color),
        color(s.background_color),
        color(s.border_color.top),
        auto(s.width),
        auto(s.height),
        auto(s.max_width),
        auto(s.min_width),
        auto(m.top),
        auto(m.right),
        auto(m.bottom),
        auto(m.left),
        auto(i.top),
        auto(i.left),
        length(p.top),
        length(p.right),
        length(p.bottom),
        length(p.left),
        s.border_width.top.to_bits(),
        s.border_width.bottom.to_bits(),
        s.opacity.to_bits(),
        s.flex_grow.to_bits(),
        s.font_weight.0 as u32 | (s.text_align as u32) << 16 | (s.font_style as u32) << 24,
        s.white_space as u32 | (s.cursor as u32) << 8 | (s.visibility as u32) << 16,
        s.decorations.as_ref().map_or(0, |d| d.len() as u32 + 1),
        s.z_index.map_or(0, |z| z as u32 ^ 0x55),
    ] {
        h.write_u32(v);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_styles_are_one_and_unused_ones_go() {
        let mut known = KnownStyles::default();
        let wide = |w: u32| ComputedStyle {
            width: LengthPercentageAuto::Px(w as f32),
            ..ComputedStyle::default()
        };
        let a = known.share(wide(1));
        assert!(Arc::ptr_eq(&a, &known.share(wide(1))));
        assert!(!Arc::ptr_eq(&a, &known.share(wide(2))));
        // Different where the key does not look.
        let mut other = wide(1);
        other.order = 7;
        assert_eq!(known.share(other.clone()).order, 7);
        for w in 0..1000 {
            drop(known.share(wide(w)));
        }
        assert!(known.styles.len() < 200);
    }
}
