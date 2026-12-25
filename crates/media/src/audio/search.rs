//! Interpolated bisection over a file whose items (Ogg pages, FLAC frames)
//! carry their stream position.

use lumen_common::Result;

use crate::source::ByteSource;

/// An item's file offset and its position in PCM frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub offset: u64,
    pub position: i64,
}

/// The last item positioned at or before `want`, or `low`. Positions grow
/// with the offset; `low` starts the searched range, `high` ends it.
/// `find(bytes, offset)` lists the complete items in `window` bytes, which
/// must hold at least two of them.
pub fn last_at_or_before(
    source: &mut dyn ByteSource,
    low: Mark,
    high: Mark,
    want: i64,
    window: u64,
    mut find: impl FnMut(&[u8], u64) -> Vec<Mark>,
) -> Result<Mark> {
    let mut best = low;
    let mut from = low.offset;
    let mut high = high;
    let mut halve = false;
    while from < high.offset {
        let distance = high.offset - from;
        let guess = if distance <= window {
            from
        } else if halve {
            from + distance / 2
        } else {
            let range = high.position.saturating_sub(best.position).max(1) as f64;
            let part = (want.saturating_sub(best.position) as f64 / range).clamp(0.0, 1.0);
            // Aim the middle of the window at the estimate.
            from + ((part * distance as f64) as u64)
                .saturating_sub(window / 2)
                .min(distance - 1)
        };
        halve = !halve;

        // Read on until an item starts in front of the upper end.
        let mut at = guess;
        let mut marks = Vec::new();
        while marks.is_empty() && at < high.offset {
            let bytes = source.probe(at, window as usize)?;
            if bytes.is_empty() {
                break;
            }
            marks = find(&bytes, at);
            marks.retain(|mark| mark.offset < high.offset);
            // Overlap: an item may straddle the two windows.
            at += window / 2;
        }
        let split = marks.partition_point(|mark| mark.position <= want);
        if split > 0 {
            best = marks[split - 1];
            from = best.offset + 1;
        }
        if split < marks.len() {
            if split > 0 {
                break;
            }
            high = Mark {
                offset: guess,
                position: marks[0].position,
            };
        } else if marks.is_empty() {
            high.offset = guess;
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Items every 100 bytes, `position` = 7 × index, in a sparse file.
    fn find(bytes: &[u8], offset: u64) -> Vec<Mark> {
        (0..bytes.len() as u64)
            .map(|i| offset + i)
            .filter(|at| at % 100 == 0 && at + 100 <= offset + bytes.len() as u64)
            .map(|at| Mark {
                offset: at,
                position: (at / 100) as i64 * 7,
            })
            .collect()
    }

    #[test]
    fn finds_every_position() {
        let file = vec![0u8; 100_000];
        let mut source: &[u8] = &file;
        let low = Mark {
            offset: 0,
            position: 0,
        };
        let high = Mark {
            offset: 100_000,
            position: 7_000,
        };
        for want in 0..7_000 {
            let mark = last_at_or_before(&mut source, low, high, want, 512, find).expect("search");
            assert_eq!(mark.offset, (want / 7 * 100) as u64, "want {want}");
        }
        let before = last_at_or_before(&mut source, low, high, -5, 512, find).expect("search");
        assert_eq!(before, low);
    }
}
