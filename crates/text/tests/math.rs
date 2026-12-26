//! What formulas are laid out with, read from an installed font.
#![cfg(windows)]

use lumen_common::mathfont::MathConstant;
use lumen_common::style::FontFamily;
use lumen_common::text::{FontDescriptor, TextSystem};

#[test]
fn the_generic_math_family_has_a_math_table() {
    let system = lumen_text::LumenTextSystem::new();
    let font = FontDescriptor {
        families: vec![FontFamily::Named("math".to_owned())].into(),
        ..FontDescriptor::from_style(&Default::default())
    };
    let shaped = system.shape("√", &font);
    let (key, sign) = (shaped.glyphs[0].font, shaped.glyphs[0].glyph_id);
    let math = system.math_font(key).expect("Cambria Math has the table");
    assert!(math.constant(MathConstant::AxisHeight) > 0.0);
    assert!(math.variants(sign, true).len() > 1);
    assert!(math.assembly(sign, true).iter().any(|p| p.extender));
    assert!(system.glyph_advance(key, sign, 16.0).unwrap() > 1.0);
}
