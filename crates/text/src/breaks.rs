//! UAX #14 line-break opportunities in the shape of the text contract.

use lumen_common::text::BreakOpportunity;
use unicode_linebreak::{BreakClass, break_property, linebreaks};

/// `true` for characters after which UAX #14 forces a break (BK, CR, LF, NL).
pub(crate) fn is_hard_break(c: char) -> bool {
    matches!(
        break_property(c as u32),
        BreakClass::Mandatory
            | BreakClass::CarriageReturn
            | BreakClass::LineFeed
            | BreakClass::NextLine
    )
}

/// Break opportunities per `ShapedText::breaks`: ascending, never offset 0,
/// and the end of the text only when the text ends with a forced break.
pub(crate) fn break_opportunities(text: &str) -> Vec<BreakOpportunity> {
    let ends_hard = text.chars().next_back().is_some_and(is_hard_break);
    linebreaks(text)
        .filter(|&(offset, _)| offset != 0 && (offset != text.len() || ends_hard))
        // Like Chrome (ICU's tailoring), no break after a solidus before a
        // letter or digit: URLs and `and/or` stay whole.
        .filter(|&(offset, op)| {
            op == unicode_linebreak::BreakOpportunity::Mandatory
                || !text[..offset].ends_with('/')
                || !text[offset..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric)
        })
        .map(|(offset, op)| BreakOpportunity {
            offset,
            mandatory: op == unicode_linebreak::BreakOpportunity::Mandatory,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::break_opportunities;
    use lumen_common::text::BreakOpportunity;

    fn soft(offset: usize) -> BreakOpportunity {
        BreakOpportunity {
            offset,
            mandatory: false,
        }
    }

    fn hard(offset: usize) -> BreakOpportunity {
        BreakOpportunity {
            offset,
            mandatory: true,
        }
    }

    #[test]
    fn words_and_newlines() {
        assert_eq!(break_opportunities("hello world"), vec![soft(6)]);
        assert_eq!(break_opportunities("a\nb"), vec![hard(2)]);
        assert_eq!(break_opportunities("a\n"), vec![hard(2)]);
        assert_eq!(break_opportunities("a\r\nb"), vec![hard(3)]);
        assert_eq!(break_opportunities(""), vec![]);
        assert_eq!(break_opportunities("word"), vec![]);
        assert_eq!(break_opportunities("  lead"), vec![soft(2)]);
    }

    #[test]
    fn cjk_breaks_between_ideographs() {
        // Each ideograph is 3 bytes; breaks are allowed between them.
        assert_eq!(break_opportunities("你好世"), vec![soft(3), soft(6)]);
    }

    #[test]
    fn no_break_after_a_solidus_inside_a_word() {
        assert_eq!(
            break_opportunities("see a/b and https://x.io/y"),
            vec![soft(4), soft(8), soft(12)]
        );
        assert_eq!(break_opportunities("a/ b"), vec![soft(3)]);
    }

    #[test]
    fn no_break_before_punctuation_or_inside_nbsp() {
        assert_eq!(break_opportunities("a, b"), vec![soft(3)]);
        assert_eq!(break_opportunities("a\u{a0}b"), vec![]);
    }
}
