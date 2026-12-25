//! Where a `<frameset>` puts its frames (HTML §15.6, Blink's rounding), and
//! the borders between them that the user drags.

use crate::dom::{Document, NodeId};
use crate::geom::{Point, Rect, Size};
use crate::style::Color;

/// Width of the borders without a `border` attribute.
const BORDER: f32 = 6.0;

/// One track of `rows` or `cols`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Track {
    Pixels(f32),
    Percent(f32),
    Relative(f32),
}

fn tracks(text: Option<&str>) -> Vec<Track> {
    let text = text.map(|t| t.trim().trim_end_matches(','));
    let Some(text) = text.filter(|t| !t.is_empty()) else {
        return vec![Track::Relative(1.0)];
    };
    let track = |t: &str| {
        let t = t.trim();
        let end = t
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(t.len());
        let number = t[..end].parse::<f32>();
        match t[end..].trim_start().chars().next() {
            Some('%') => Track::Percent(number.unwrap_or(0.0)),
            Some('*') => Track::Relative(number.unwrap_or(1.0).max(1.0)),
            _ if number.is_err() => Track::Relative(1.0),
            _ => Track::Pixels(number.unwrap_or(0.0)),
        }
    };
    text.split(',').map(track).collect()
}

/// The sizes of `tracks` in `space` px, whole ones; `moved`: how far the user
/// dragged the border after each.
fn sizes(tracks: &[Track], space: f32, moved: &[f32]) -> Vec<f32> {
    let space = space.max(0.0).floor();
    let mut out = vec![0.0; tracks.len()];
    let mut left = space;
    // Pixels first, then percentages, then the shares of what is left; too
    // much of one kind shrinks to fit.
    let mut place = |out: &mut Vec<f32>, wanted: &dyn Fn(Track) -> Option<f32>| {
        let total: f32 = tracks.iter().filter_map(|&t| wanted(t)).sum();
        let scale = if total > left { left / total } else { 1.0 };
        for (o, &t) in out.iter_mut().zip(tracks) {
            if let Some(w) = wanted(t) {
                *o = (w * scale).floor();
                left -= *o;
            }
        }
        left
    };
    place(&mut out, &|t| match t {
        Track::Pixels(v) => Some(v.floor()),
        _ => None,
    });
    let rest = place(&mut out, &|t| match t {
        Track::Percent(v) => Some((v * space / 100.0).floor()),
        _ => None,
    });
    let shares: f32 = tracks
        .iter()
        .map(|t| if let Track::Relative(v) = t { *v } else { 0.0 })
        .sum();
    let mut rest = rest;
    if shares > 0.0 {
        let whole = rest;
        let mut last = 0;
        for (i, t) in tracks.iter().enumerate() {
            if let Track::Relative(v) = t {
                out[i] = (whole * v / shares).floor();
                rest -= out[i];
                last = i;
            }
        }
        out[last] += rest;
    } else if rest > 0.0 {
        // Nobody takes the rest: percentages grow, else pixels.
        let percent = tracks.iter().any(|t| matches!(t, Track::Percent(_)));
        let grows = |t: &Track| matches!(t, Track::Percent(_)) == percent;
        let total: f32 = std::iter::zip(tracks, &out)
            .filter(|(t, _)| grows(t))
            .map(|(_, v)| v)
            .sum();
        let whole = rest;
        for (o, _) in out.iter_mut().zip(tracks).filter(|(_, t)| grows(t)) {
            let more = if total > 0.0 {
                (whole * *o / total).floor()
            } else {
                0.0
            };
            *o += more;
            rest -= more;
        }
        if let Some(o) = out.last_mut() {
            *o += rest;
        }
    }
    // A drag that would leave nothing of a frame counts no more.
    let mut dragged = out.clone();
    for (i, d) in moved.iter().enumerate().take(out.len().saturating_sub(1)) {
        dragged[i] += d;
        dragged[i + 1] -= d;
    }
    if dragged.iter().any(|&v| v <= 0.0) {
        out
    } else {
        dragged
    }
}

/// Frames of a frameset and borders between them.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub columns: Vec<f32>,
    pub rows: Vec<f32>,
    pub border: f32,
    pub color: Option<Color>,
}

/// How far the user dragged the borders of a frameset.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dragged {
    pub columns: Vec<f32>,
    pub rows: Vec<f32>,
}

/// A border of a frameset: after column or row `index`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Border {
    pub frameset: NodeId,
    pub column: bool,
    pub index: usize,
}

fn is_frameset(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|e| e.is("frameset"))
}

/// The frameset a frame or frameset is in.
fn outer(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.node(node).parent().filter(|&p| is_frameset(doc, p))
}

/// The nearest value of an attribute that inner framesets take over.
fn inherited<'a>(doc: &'a Document, frameset: NodeId, name: &str) -> Option<&'a str> {
    std::iter::successors(Some(frameset), |&n| outer(doc, n))
        .find_map(|n| doc.element(n)?.attr(name))
}

/// The frames and framesets in `frameset`, in the order of its cells.
fn cells(doc: &Document, frameset: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    doc.children(frameset).filter(|&n| {
        doc.element(n)
            .is_some_and(|e| e.is("frame") || e.is("frameset"))
    })
}

impl Grid {
    pub fn of(doc: &Document, frameset: NodeId, size: Size) -> Grid {
        let attr = |name| doc.element(frameset).and_then(|e| e.attr(name));
        let none = inherited(doc, frameset, "frameborder")
            .is_some_and(|v| matches!(v.trim(), "0" | "no" | "No" | "NO"));
        let border = if none {
            0.0
        } else {
            inherited(doc, frameset, "border")
                .and_then(|v| v.trim().parse::<f32>().ok())
                .map_or(BORDER, |v| v.max(0.0).floor())
        };
        let none = Dragged::default();
        let moved = doc.frames_dragged(frameset).unwrap_or(&none);
        let axis = |name, space: f32, moved: &[f32]| {
            let tracks = tracks(attr(name));
            let borders = border * (tracks.len() - 1) as f32;
            sizes(&tracks, space - borders, moved)
        };
        Grid {
            columns: axis("cols", size.width, &moved.columns),
            rows: axis("rows", size.height, &moved.rows),
            border,
            color: inherited(doc, frameset, "bordercolor").and_then(|v| {
                let (r, g, b) = crate::datetime::parse_color(v.trim())?;
                Some(Color { r, g, b, a: 255 })
            }),
        }
    }

    /// The `index`-th cell, from the frameset's corner; empty when there is
    /// none.
    fn cell(&self, index: usize) -> Rect {
        let n = self.columns.len();
        let along = |sizes: &[f32], i: usize| {
            let before = sizes[..i].iter().fold(0.0, |x, v| x + v + self.border);
            (before, sizes[i])
        };
        if index >= n * self.rows.len() {
            return Rect::default();
        }
        let ((x, width), (y, height)) = (
            along(&self.columns, index % n),
            along(&self.rows, index / n),
        );
        Rect::new(x, y, width, height)
    }
}

/// Where `node` (a frame, or a frameset, the outermost one with the whole
/// `viewport`) is in the frameset around it; `None` for one that is not part
/// of a frameset page.
pub fn place(doc: &Document, node: NodeId, viewport: Size) -> Option<Rect> {
    let Some(frameset) = outer(doc, node) else {
        let root = is_frameset(doc, node) && doc.node(node).parent() == doc.document_element();
        return root.then(|| Rect::new(0.0, 0.0, viewport.width, viewport.height));
    };
    let size = place(doc, frameset, viewport)?.size();
    let index = cells(doc, frameset).position(|n| n == node)?;
    Some(Grid::of(doc, frameset, size).cell(index))
}

/// The border at `at` (from the corner of `frameset`) that the user may drag.
pub fn border_at(doc: &Document, frameset: NodeId, at: Point, viewport: Size) -> Option<Border> {
    let grid = Grid::of(doc, frameset, place(doc, frameset, viewport)?.size());
    let on = |sizes: &[f32], v: f32| {
        let mut start = 0.0;
        sizes[..sizes.len() - 1].iter().position(|s| {
            let border = start + s;
            start = border + grid.border;
            v >= border && v < start
        })
    };
    let n = grid.columns.len();
    // A `noresize` frame holds the borders around it.
    let held = |column: bool, index: usize| {
        cells(doc, frameset).enumerate().any(|(i, cell)| {
            let line = if column { i % n } else { i / n };
            (line == index || line == index + 1) && holds(doc, cell)
        })
    };
    let border = |column, index: Option<usize>| {
        let index = index.filter(|&i| !held(column, i))?;
        Some(Border {
            frameset,
            column,
            index,
        })
    };
    border(true, on(&grid.columns, at.x)).or_else(|| border(false, on(&grid.rows, at.y)))
}

fn holds(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|e| e.has_attr("noresize"))
        || is_frameset(doc, node) && cells(doc, node).any(|n| holds(doc, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chromium's sizes in 1365 px less the borders.
    #[test]
    fn tracks_share_the_space() {
        let of = |text: &str| {
            let t = tracks(Some(text));
            sizes(&t, 1365.0 - 6.0 * (t.len() - 1) as f32, &[])
        };
        assert_eq!(of("200,*"), [200.0, 1159.0]);
        assert_eq!(of("800,800"), [679.0, 680.0]);
        assert_eq!(of("1*,3*"), [339.0, 1020.0]);
        assert_eq!(of("100,200"), [453.0, 906.0]);
        assert_eq!(of("30%,30%"), [679.0, 680.0]);
        assert_eq!(of("100,20%,*,2*"), [100.0, 269.0, 326.0, 652.0]);
        assert_eq!(tracks(None), [Track::Relative(1.0)]);
    }

    #[test]
    fn borders_move_unless_a_frame_would_vanish() {
        let t = tracks(Some("200,*"));
        assert_eq!(sizes(&t, 1000.0, &[100.0]), [300.0, 700.0]);
        assert_eq!(sizes(&t, 1000.0, &[-250.0]), [200.0, 800.0]);
    }
}
