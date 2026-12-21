//! Text-editing primitives for form controls (PLAN.md §9.2 "Editing
//! model"): grapheme/word/paragraph boundaries (UAX #29 via
//! `unicode-segmentation`), value normalization for pasted text, UTF-16
//! lengths for `maxlength`, and the bounded undo history of the focused
//! control. Offsets are UTF-8 byte offsets on `char` boundaries.

use std::collections::VecDeque;

use lumen_common::forms::TextSelection;
use unicode_segmentation::UnicodeSegmentation;

/// Most undo steps kept for the focused control.
pub(crate) const MAX_UNDO_STEPS: usize = 100;
/// Most bytes of removed + inserted text kept by one control's history.
pub(crate) const MAX_UNDO_BYTES: usize = 64 * 1024;

/// The selection spanning `anchor` → `focus`.
pub(crate) fn selection(anchor: usize, focus: usize) -> TextSelection {
    let (a, f) = (to_u32(anchor), to_u32(focus));
    if f < a {
        TextSelection {
            start: f,
            end: a,
            backward: true,
        }
    } else {
        TextSelection {
            start: a,
            end: f,
            backward: false,
        }
    }
}

pub(crate) fn to_u32(offset: usize) -> u32 {
    u32::try_from(offset).unwrap_or(u32::MAX)
}

/// `sel` clamped to `value` and to `char` boundaries.
pub(crate) fn clamp_selection(value: &str, sel: TextSelection) -> TextSelection {
    let fix = |o: u32| floor_char(value, o as usize);
    let (start, end) = (fix(sel.start), fix(sel.end));
    let mut out = selection(start.min(end), start.max(end));
    out.backward = sel.backward && start < end;
    out
}

/// The largest `char` boundary ≤ `i` (clamped to the length).
pub(crate) fn floor_char(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The previous code point boundary (Backspace deletes one code point).
pub(crate) fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

pub(crate) fn next_grapheme(s: &str, i: usize) -> usize {
    s[i..].graphemes(true).next().map_or(i, |g| i + g.len())
}

pub(crate) fn prev_grapheme(s: &str, i: usize) -> usize {
    s[..i]
        .graphemes(true)
        .next_back()
        .map_or(i, |g| i - g.len())
}

fn is_space(segment: &str) -> bool {
    segment.chars().all(char::is_whitespace)
}

/// Ctrl+→ (Windows): past the rest of the current word, then past the
/// following whitespace, to the start of the next word.
pub(crate) fn next_word(s: &str, i: usize) -> usize {
    let mut in_space = false;
    for (start, segment) in s[i..].split_word_bound_indices() {
        if is_space(segment) {
            in_space = true;
        } else if in_space {
            return i + start;
        }
    }
    s.len()
}

/// Ctrl+←: back over whitespace, then to the start of the word before.
pub(crate) fn prev_word(s: &str, i: usize) -> usize {
    let segments: Vec<(usize, &str)> = s[..i].split_word_bound_indices().collect();
    segments
        .iter()
        .rev()
        .find(|(_, segment)| !is_space(segment))
        .map_or(0, |&(start, _)| start)
}

/// The word (or whitespace run, or punctuation) at `i` (double click).
pub(crate) fn word_at(s: &str, i: usize) -> (usize, usize) {
    let mut last = (s.len(), s.len());
    for (start, segment) in s.split_word_bound_indices() {
        let end = start + segment.len();
        if (start..end).contains(&i) {
            return (start, end);
        }
        last = (start, end);
    }
    last
}

/// The paragraph (between line feeds) at `i` (triple click in a textarea;
/// Home/End without layout geometry).
pub(crate) fn paragraph_at(s: &str, i: usize) -> (usize, usize) {
    let start = s[..i].rfind('\n').map_or(0, |p| p + 1);
    let end = s[i..].find('\n').map_or(s.len(), |p| i + p);
    (start, end)
}

/// Length in UTF-16 code units (`maxlength`/`minlength`).
pub(crate) fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The longest prefix of `s` made of whole graphemes that fits in `units`
/// UTF-16 code units.
pub(crate) fn truncate_utf16(s: &str, units: usize) -> &str {
    let mut used = 0;
    let mut end = 0;
    for g in s.graphemes(true) {
        used += utf16_len(g);
        if used > units {
            break;
        }
        end += g.len();
    }
    &s[..end]
}

/// CRLF and lone CR → LF (textarea values).
pub(crate) fn normalize_lf(s: &str) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s.to_owned()
    }
}

/// Line breaks → single spaces (text pasted into an `<input>`).
pub(crate) fn line_breaks_to_spaces(s: &str) -> String {
    normalize_lf(s).replace('\n', " ")
}

/// Characters a number field accepts from the keyboard or a paste.
pub(crate) fn is_number_char(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')
}

/// One undoable edit: `removed` at `offset` was replaced by `inserted`.
#[derive(Debug)]
struct Step {
    offset: usize,
    removed: String,
    inserted: String,
    before: TextSelection,
    after: TextSelection,
    typing: bool,
}

impl Step {
    fn bytes(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }
}

/// Undo/redo history of the focused text control (≤ [`MAX_UNDO_STEPS`],
/// ≤ [`MAX_UNDO_BYTES`]); consecutive typing is grouped into word runs.
#[derive(Debug, Default)]
pub(crate) struct History {
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    bytes: usize,
}

impl History {
    /// Record an edit (clears the redo list). `typing` edits merge with the
    /// previous typing step unless a new word starts.
    pub fn record(
        &mut self,
        offset: usize,
        removed: &str,
        inserted: &str,
        before: TextSelection,
        after: TextSelection,
        typing: bool,
    ) {
        self.bytes -= self.redo.drain(..).map(|s| s.bytes()).sum::<usize>();
        if typing
            && removed.is_empty()
            && let Some(last) = self.undo.back_mut()
            && last.typing
            && last.offset + last.inserted.len() == offset
        {
            let starts_word = inserted.starts_with(char::is_whitespace)
                && !last.inserted.ends_with(char::is_whitespace);
            if !starts_word {
                last.inserted.push_str(inserted);
                last.after = after;
                self.bytes += inserted.len();
                self.trim();
                return;
            }
        }
        let step = Step {
            offset,
            removed: removed.to_owned(),
            inserted: inserted.to_owned(),
            before,
            after,
            typing,
        };
        if step.bytes() > MAX_UNDO_BYTES {
            // Too big to keep: older steps would no longer apply.
            self.clear();
            return;
        }
        self.bytes += step.bytes();
        self.undo.push_back(step);
        self.trim();
    }

    fn trim(&mut self) {
        while self.undo.len() > MAX_UNDO_STEPS || self.bytes > MAX_UNDO_BYTES {
            let Some(old) = self.undo.pop_front() else {
                break;
            };
            self.bytes -= old.bytes();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes = 0;
    }

    /// Undo the last step on `value`; returns the selection to restore.
    pub fn undo(&mut self, value: &mut String) -> Option<TextSelection> {
        let step = self.undo.pop_back()?;
        let range = step.offset..step.offset + step.inserted.len();
        if value.get(range.clone()) != Some(step.inserted.as_str()) {
            self.clear();
            return None;
        }
        value.replace_range(range, &step.removed);
        let sel = step.before;
        self.redo.push(step);
        Some(sel)
    }

    /// Redo the last undone step on `value`.
    pub fn redo(&mut self, value: &mut String) -> Option<TextSelection> {
        let step = self.redo.pop()?;
        let range = step.offset..step.offset + step.removed.len();
        if value.get(range.clone()) != Some(step.removed.as_str()) {
            self.clear();
            return None;
        }
        value.replace_range(range, &step.inserted);
        let sel = step.after;
        self.undo.push_back(step);
        Some(sel)
    }

    /// Bytes held (for the §9.4 budget).
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries() {
        let s = "héllo wörld";
        assert_eq!(next_grapheme(s, 1), 3);
        assert_eq!(prev_grapheme(s, 3), 1);
        assert_eq!(
            prev_char("e\u{301}", 3),
            1,
            "backspace removes one code point"
        );
        assert_eq!(
            next_grapheme("e\u{301}x", 0),
            3,
            "delete removes the cluster"
        );
        assert_eq!(next_word(s, 0), 7);
        assert_eq!(next_word(s, 7), s.len());
        assert_eq!(prev_word(s, s.len()), 7);
        assert_eq!(prev_word(s, 7), 0);
        assert_eq!(word_at(s, 2), (0, 6));
        assert_eq!(paragraph_at("ab\ncd\nef", 4), (3, 5));
    }

    #[test]
    fn lengths_and_normalization() {
        assert_eq!(utf16_len("😀a"), 3);
        assert_eq!(truncate_utf16("ab😀c", 3), "ab");
        assert_eq!(truncate_utf16("abc", 10), "abc");
        assert_eq!(normalize_lf("a\r\nb\rc"), "a\nb\nc");
        assert_eq!(line_breaks_to_spaces("a\r\nb\nc"), "a b c");
        let sel = clamp_selection("é", TextSelection::caret(1));
        assert_eq!(sel, TextSelection::caret(0));
        assert_eq!(selection(4, 1).focus(), 1);
    }

    #[test]
    fn typing_groups_into_words_and_undoes() {
        let mut h = History::default();
        let mut value = String::new();
        for ch in "hi yo".chars() {
            let at = value.len();
            value.push(ch);
            let after = TextSelection::caret(to_u32(value.len()));
            h.record(
                at,
                "",
                &ch.to_string(),
                TextSelection::caret(to_u32(at)),
                after,
                true,
            );
        }
        assert_eq!(h.undo(&mut value), Some(TextSelection::caret(2)));
        assert_eq!(value, "hi");
        assert_eq!(h.undo(&mut value), Some(TextSelection::caret(0)));
        assert_eq!(value, "");
        assert_eq!(h.redo(&mut value), Some(TextSelection::caret(2)));
        assert_eq!(value, "hi");
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::default();
        let mut value = String::new();
        for i in 0..150 {
            let at = value.len();
            value.push('x');
            h.record(
                at,
                "",
                "x",
                TextSelection::caret(i),
                TextSelection::caret(i + 1),
                false,
            );
        }
        let mut undone = 0;
        while h.undo(&mut value).is_some() {
            undone += 1;
        }
        assert_eq!(undone, MAX_UNDO_STEPS);
        let big = "y".repeat(MAX_UNDO_BYTES + 1);
        h.record(
            0,
            "",
            &big,
            TextSelection::caret(0),
            TextSelection::caret(0),
            false,
        );
        assert!(!h.can_undo() && h.bytes() == 0);
    }
}
