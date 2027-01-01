//! Static font tables: CSS generic families and per-character fallback lists.
//!
//! Windows names come first (the target platform); common Linux/macOS names
//! follow so development machines still resolve something sensible.

use lumen_common::style::FontFamily;
use lumen_common::text::FontScript;
use unicode_linebreak::{BreakClass, break_property};

/// Family used when no family in a descriptor resolves (browser default).
pub(crate) const DEFAULT_FAMILY: &[&str] = SERIF;

const SERIF: &[&str] = &[
    "Times New Roman",
    "Liberation Serif",
    "DejaVu Serif",
    "Times",
];
const SANS_SERIF: &[&str] = &["Arial", "Liberation Sans", "DejaVu Sans", "Helvetica"];
const MONOSPACE: &[&str] = &[
    "Consolas",
    "Courier New",
    "Liberation Mono",
    "DejaVu Sans Mono",
    "Menlo",
];
const CURSIVE: &[&str] = &["Comic Sans MS", "URW Chancery L", "Apple Chancery"];
const FANTASY: &[&str] = &["Impact", "Papyrus"];
const SYSTEM_UI: &[&str] = &[
    "Segoe UI",
    "Cantarell",
    "Ubuntu",
    "DejaVu Sans",
    "Helvetica Neue",
];

/// Platform family names for a generic family; `None` for named families.
pub(crate) fn generic_names(family: &FontFamily) -> Option<&'static [&'static str]> {
    match family {
        FontFamily::Named(_) => None,
        FontFamily::Serif => Some(SERIF),
        FontFamily::SansSerif => Some(SANS_SERIF),
        FontFamily::Monospace => Some(MONOSPACE),
        FontFamily::Cursive => Some(CURSIVE),
        FontFamily::Fantasy => Some(FANTASY),
        FontFamily::SystemUi => Some(SYSTEM_UI),
    }
}

/// The fonts Chrome on Windows gives a generic family in documents of
/// `script`; empty when they are [`generic_names`].
pub(crate) fn script_names(family: &FontFamily, script: FontScript) -> &'static [&'static str] {
    use FontFamily::{Cursive, Monospace, SansSerif, Serif};
    match (script, family) {
        (FontScript::Japanese, SansSerif | Serif) => &["Yu Gothic", "Meiryo"],
        (FontScript::Japanese, Monospace) => &["MS Gothic"],
        (FontScript::Korean, SansSerif | Serif | Monospace | Cursive) => &["Malgun Gothic"],
        (FontScript::SimplifiedHan, SansSerif) => &["Noto Sans SC", "Microsoft YaHei"],
        (FontScript::SimplifiedHan, Serif) => &["Noto Serif SC", "SimSun"],
        (FontScript::SimplifiedHan, Monospace) => &["NSimSun"],
        (FontScript::SimplifiedHan, Cursive) => &["KaiTi"],
        (FontScript::TraditionalHan, SansSerif | Serif | Monospace | Cursive) => {
            &["Microsoft JhengHei"]
        }
        (FontScript::Cyrillic | FontScript::Arabic, Monospace) => &["Courier New"],
        (FontScript::Arabic, SansSerif) => &["Segoe UI"],
        (FontScript::Devanagari, SansSerif | Serif) => &["Nirmala UI"],
        _ => &[],
    }
}

/// Well-known family names missing on Windows, mapped like browsers do
/// there (e.g. `Helvetica` → Arial). `lower` must be lowercase.
pub(crate) fn alias_names(lower: &str) -> Option<&'static [&'static str]> {
    match lower {
        "helvetica" => Some(SANS_SERIF),
        "times" | "ms serif" => Some(SERIF),
        "courier" => Some(&["Courier New"]),
        "ms sans serif" => Some(&["Microsoft Sans Serif"]),
        "math" => Some(&["Cambria Math"]),
        "system-ui" => Some(SYSTEM_UI),
        _ => None,
    }
}

/// Fonts tried first for characters with emoji presentation.
pub(crate) const EMOJI: &[&str] = &["Segoe UI Emoji", "Noto Color Emoji", "Apple Color Emoji"];

const JAPANESE: &[&str] = &[
    "Yu Gothic",
    "Meiryo",
    "MS Gothic",
    "Noto Sans CJK JP",
    "Microsoft YaHei",
];
const KOREAN: &[&str] = &["Malgun Gothic", "Gulim", "Noto Sans CJK KR"];
const CHINESE: &[&str] = &[
    "Microsoft YaHei",
    "SimSun",
    "Yu Gothic",
    "MS Gothic",
    "Malgun Gothic",
    "Noto Sans CJK SC",
];
const TRADITIONAL_CHINESE: &[&str] = &["Microsoft JhengHei", "Microsoft YaHei", "SimSun"];
const THAI: &[&str] = &["Tahoma", "Leelawadee UI", "Noto Sans Thai"];
const LAO: &[&str] = &["Leelawadee UI", "Noto Sans Lao"];
const THAANA: &[&str] = &["MV Boli"];
const TAI_LE: &[&str] = &["Microsoft Tai Le"];
const GEORGIAN: &[&str] = &["Sylfaen", "Segoe UI"];
const INDIC: &[&str] = &["Nirmala UI", "Noto Sans Devanagari"];
const MIDDLE_EASTERN: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Tahoma",
    "Noto Sans Arabic",
    "DejaVu Sans",
];
const ETHIOPIC: &[&str] = &["Ebrima", "Noto Sans Ethiopic"];
const AMERICAS: &[&str] = &["Gadugi"];
const TIBETAN: &[&str] = &["Microsoft Himalaya"];
const MYANMAR: &[&str] = &["Myanmar Text"];
const KHMER: &[&str] = &["Leelawadee UI", "Khmer UI"];
const SYMBOLS: &[&str] = &["Segoe UI Symbol", "Cambria Math", "DejaVu Sans"];

/// Script-specific fallback families for `c` in text of `script`, tried
/// after the descriptor's own families.
pub(crate) fn script_fallback(c: char, script: FontScript) -> &'static [&'static str] {
    let chinese = match script {
        FontScript::Japanese => JAPANESE,
        FontScript::Korean => KOREAN,
        FontScript::TraditionalHan => TRADITIONAL_CHINESE,
        _ => CHINESE,
    };
    match c as u32 {
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => JAPANESE,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => KOREAN,
        0x2E80..=0x2FFF
        | 0x3000..=0x303F
        | 0x3100..=0x312F
        | 0x31A0..=0x31EF
        | 0x3200..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF => chinese,
        0x0E00..=0x0E7F => THAI,
        0x0E80..=0x0EFF | 0x1A00..=0x1A1F => LAO,
        0x0780..=0x07BF => THAANA,
        0x1950..=0x197F => TAI_LE,
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => GEORGIAN,
        0x0900..=0x0DFF => INDIC,
        0x0590..=0x08FF => MIDDLE_EASTERN,
        0x1200..=0x139F | 0x2D80..=0x2DDF | 0x1E900..=0x1E95F => ETHIOPIC,
        0x13A0..=0x167F => AMERICAS,
        0x0F00..=0x0FFF => TIBETAN,
        0x1000..=0x109F => MYANMAR,
        0x1780..=0x17FF => KHMER,
        0x2190..=0x2BFF => SYMBOLS,
        _ => &[],
    }
}

/// Fallback families tried for every character no earlier font covers.
pub(crate) const GENERAL: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Segoe UI Symbol",
    "Cambria Math",
    "Microsoft YaHei",
    "Nirmala UI",
    "Segoe UI Historic",
    "Segoe UI Emoji",
    "DejaVu Sans",
    "Noto Sans",
    "Noto Sans CJK SC",
    "Noto Color Emoji",
];

/// Characters that must stay in the font of the preceding character so a
/// grapheme cluster is never split across fonts (combining marks, variation
/// selectors, ZWJ, emoji modifiers, tag characters).
pub(crate) fn continues_cluster(c: char) -> bool {
    matches!(
        break_property(c as u32),
        BreakClass::CombiningMark | BreakClass::ZeroWidthJoiner | BreakClass::EmojiModifier
    ) || matches!(c as u32, 0xFE00..=0xFE0F | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

/// Emoji presentation: pictographs in the SMP emoji blocks, or anything
/// followed by VARIATION SELECTOR-16.
pub(crate) fn wants_emoji(c: char, next: Option<char>) -> bool {
    matches!(c as u32, 0x1F000..=0x1FAFF) || next == Some('\u{FE0F}')
}

/// Characters never worth a fallback search (controls, private use,
/// noncharacters): they keep the current font and shape to `.notdef` or an
/// invisible glyph.
pub(crate) fn skip_fallback(c: char) -> bool {
    let cp = c as u32;
    c.is_control()
        || matches!(cp, 0xE000..=0xF8FF | 0xF0000..=0x10FFFF | 0xFDD0..=0xFDEF)
        || cp & 0xFFFE == 0xFFFE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert!(continues_cluster('\u{301}'));
        assert!(continues_cluster('\u{200D}'));
        assert!(continues_cluster('\u{FE0F}'));
        assert!(continues_cluster('\u{1F3FB}'));
        assert!(!continues_cluster('a'));
        assert!(wants_emoji('😀', None));
        assert!(wants_emoji('❤', Some('\u{FE0F}')));
        assert!(!wants_emoji('❤', None));
        assert!(skip_fallback('\n'));
        assert!(skip_fallback('\u{E000}'));
        assert!(!skip_fallback('a'));
        assert_eq!(script_fallback('你', FontScript::Common), CHINESE);
        assert_eq!(script_fallback('あ', FontScript::Common), JAPANESE);
        assert_eq!(script_fallback('한', FontScript::Common), KOREAN);
        assert!(script_fallback('a', FontScript::Common).is_empty());
        // As in Chromium (the languages of wikipedia.org).
        for (c, font) in [
            ('ไ', "Tahoma"),
            ('ລ', "Leelawadee UI"),
            ('ދ', "MV Boli"),
            ('ქ', "Sylfaen"),
        ] {
            assert_eq!(script_fallback(c, FontScript::Common)[0], font);
        }
        assert_eq!(generic_names(&FontFamily::SansSerif).unwrap()[0], "Arial");
        assert_eq!(
            generic_names(&FontFamily::Monospace).unwrap()[0],
            "Consolas"
        );
        assert!(generic_names(&FontFamily::Named("X".into())).is_none());
    }
}
