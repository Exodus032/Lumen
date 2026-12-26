//! UAX #9 for inline formatting contexts: paragraph embedding levels (via
//! `unicode-bidi`) and per-line visual reordering of line pieces.
//!
//! The whole IFC is one bidi paragraph (forced breaks act as paragraph
//! separators); atomic inlines are U+FFFC; inline boxes with
//! `unicode-bidi: embed/isolate/bidi-override/isolate-override/plaintext`
//! contribute the corresponding explicit formatting characters. Scratch
//! buffers live only while a run is finished.

use lumen_common::style::{ComputedStyle, Direction, UnicodeBidi};
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};

use crate::inline::{InlineBox, Item};

/// Whether `s` contains anything that can produce a non-zero level in an
/// LTR paragraph (strong RTL, Arabic numbers or explicit controls).
fn has_rtl(s: &str) -> bool {
    !s.is_ascii()
        && s.chars().any(|c| {
            matches!(
                bidi_class(c),
                BidiClass::R
                    | BidiClass::AL
                    | BidiClass::AN
                    | BidiClass::RLE
                    | BidiClass::RLO
                    | BidiClass::RLI
                    | BidiClass::LRE
                    | BidiClass::LRO
                    | BidiClass::LRI
                    | BidiClass::FSI
                    | BidiClass::PDF
                    | BidiClass::PDI
            )
        })
}

/// Fast path: whether the IFC needs the bidi algorithm at all. Without
/// anything right-to-left, embeddings and isolates (every block of the UA
/// sheet is one) only make even levels: the order stays.
pub(crate) fn needs_bidi<'a>(
    container: &ComputedStyle,
    boxes: &[InlineBox],
    mut texts: impl Iterator<Item = &'a str>,
) -> bool {
    container.direction == Direction::Rtl
        || boxes.iter().any(|b| {
            b.style.unicode_bidi != UnicodeBidi::Normal && b.style.direction == Direction::Rtl
        })
        || texts.any(has_rtl)
}

fn opener(ub: UnicodeBidi, dir: Direction, out: &mut String) {
    let rtl = dir == Direction::Rtl;
    match ub {
        UnicodeBidi::Normal => {}
        UnicodeBidi::Embed => out.push(if rtl { '\u{202B}' } else { '\u{202A}' }),
        UnicodeBidi::Isolate => out.push(if rtl { '\u{2067}' } else { '\u{2066}' }),
        UnicodeBidi::BidiOverride => out.push(if rtl { '\u{202E}' } else { '\u{202D}' }),
        UnicodeBidi::IsolateOverride => {
            out.push(if rtl { '\u{2067}' } else { '\u{2066}' });
            out.push(if rtl { '\u{202E}' } else { '\u{202D}' });
        }
        UnicodeBidi::Plaintext => out.push('\u{2068}'),
    }
}

fn closer(ub: UnicodeBidi, out: &mut String) {
    match ub {
        UnicodeBidi::Normal => {}
        UnicodeBidi::Embed | UnicodeBidi::BidiOverride => out.push('\u{202C}'),
        UnicodeBidi::Isolate | UnicodeBidi::Plaintext => out.push('\u{2069}'),
        UnicodeBidi::IsolateOverride => out.push_str("\u{202C}\u{2069}"),
    }
}

/// Levels of one IFC.
pub(crate) struct Resolved {
    /// Per text (in `texts` order): `(start, end, level)` byte ranges of
    /// equal level, covering the text.
    pub text_runs: Vec<Vec<(usize, usize, u8)>>,
    /// Per item: the level of atomic inlines (others are filled in later).
    pub item_levels: Vec<u8>,
}

/// Run UAX #9 over the IFC's content.
pub(crate) fn resolve(
    items: &[Item],
    boxes: &[InlineBox],
    texts: &[&str],
    container: &ComputedStyle,
) -> Resolved {
    let mut para = String::new();
    let mut text_pos = vec![0usize; texts.len()];
    let mut item_pos = vec![usize::MAX; items.len()];
    // An override on the block container itself applies to all its content.
    let block_override = matches!(
        container.unicode_bidi,
        UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride
    );
    if block_override {
        para.push(if container.direction == Direction::Rtl {
            '\u{202E}'
        } else {
            '\u{202D}'
        });
    }
    for (i, item) in items.iter().enumerate() {
        match *item {
            Item::Text(t) => {
                text_pos[t as usize] = para.len();
                para.push_str(texts[t as usize]);
            }
            Item::Atomic { .. } => {
                item_pos[i] = para.len();
                para.push('\u{FFFC}');
            }
            Item::Start(b) => {
                let bx = &boxes[b as usize];
                opener(bx.style.unicode_bidi, bx.style.direction, &mut para);
            }
            Item::End(b) => closer(boxes[b as usize].style.unicode_bidi, &mut para),
            Item::Break { .. } => para.push('\n'),
            Item::Float { .. } | Item::Abs { .. } => {}
        }
    }
    let base = match container.unicode_bidi {
        UnicodeBidi::Plaintext => None,
        _ if container.direction == Direction::Rtl => Some(Level::rtl()),
        _ => Some(Level::ltr()),
    };
    let info = BidiInfo::new(&para, base);
    let level_at = |pos: usize| info.levels.get(pos).map_or(0, |l| l.number());
    let text_runs = texts
        .iter()
        .zip(&text_pos)
        .map(|(t, &pos)| {
            let mut runs: Vec<(usize, usize, u8)> = Vec::new();
            for (i, _) in t.char_indices() {
                let l = level_at(pos + i);
                match runs.last_mut() {
                    Some(r) if r.2 == l => {}
                    Some(r) => {
                        r.1 = i;
                        runs.push((i, t.len(), l));
                    }
                    None => runs.push((0, t.len(), l)),
                }
            }
            if let Some(r) = runs.last_mut() {
                r.1 = t.len();
            }
            runs
        })
        .collect();
    let item_levels = item_pos
        .iter()
        .map(|&p| if p == usize::MAX { 0 } else { level_at(p) })
        .collect();
    Resolved {
        text_runs,
        item_levels,
    }
}

/// Levels for zero-width items (box edges, floats, abspos, breaks): the
/// smaller of the nearest content levels before and after, so box edges
/// bracket their content after reordering.
pub(crate) fn fill_edge_levels(items: &[Item], levels: &mut [u8], para: u8) {
    let is_content = |it: &Item| matches!(it, Item::Text(_) | Item::Atomic { .. });
    let mut prev = vec![None; items.len()];
    let mut last = None;
    for (i, it) in items.iter().enumerate() {
        if is_content(it) {
            last = Some(levels[i]);
        } else {
            prev[i] = last;
        }
    }
    let mut next = None;
    for i in (0..items.len()).rev() {
        if is_content(&items[i]) {
            next = Some(levels[i]);
        } else {
            levels[i] = match (prev[i], next) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => para,
            };
        }
    }
}

/// Visual order (L2) of one line's pieces given their levels: indices into
/// `levels` from left to right.
pub(crate) fn visual_order(levels: &[u8]) -> Vec<usize> {
    let lv: Vec<Level> = levels
        .iter()
        .map(|&l| Level::new(l).unwrap_or_else(|_| Level::ltr()))
        .collect();
    BidiInfo::reorder_visual(&lv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_rtl_runs() {
        assert_eq!(visual_order(&[0, 1, 1, 0]), [0, 2, 1, 3]);
        assert_eq!(visual_order(&[1, 2, 2, 1]), [3, 1, 2, 0]);
    }

    #[test]
    fn detects_rtl_text() {
        assert!(!has_rtl("plain ascii"));
        assert!(!has_rtl("straße"));
        assert!(has_rtl("abc \u{05D0}\u{05D1}"));
    }
}
