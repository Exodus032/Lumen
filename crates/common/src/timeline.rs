//! Scroll-driven animations (CSS Scroll-driven Animations 1): the timelines
//! of `animation-timeline` and the ranges of `animation-range-*`. The style
//! engine parses them; the page finds where on them each animation is.

use std::sync::Arc;

use crate::dom::NodeId;

/// `block | inline | x | y`, for horizontal text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Axis {
    #[default]
    Vertical,
    Horizontal,
}

impl Axis {
    pub fn parse(word: &str) -> Option<Axis> {
        Some(match word {
            "block" | "y" => Axis::Vertical,
            "inline" | "x" => Axis::Horizontal,
            _ => return None,
        })
    }
}

/// The scroll container a `scroll()` timeline follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scroller {
    #[default]
    Nearest,
    Root,
    Itself,
}

/// A length and a percentage.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offset {
    pub px: f32,
    pub percent: f32,
}

impl Offset {
    /// `10%`, `20px` or `0`.
    fn parse(text: &str) -> Option<Offset> {
        let number = |t: &str| t.parse::<f32>().ok().filter(|v| v.is_finite());
        let (px, percent) = match (text.strip_suffix('%'), text.strip_suffix("px")) {
            (Some(p), _) => (0.0, number(p)? / 100.0),
            (_, Some(p)) => (number(p)?, 0.0),
            _ => (number(text).filter(|v| *v == 0.0)?, 0.0),
        };
        Some(Offset { px, percent })
    }

    pub fn of(self, basis: f32) -> f32 {
        self.px + self.percent * basis
    }
}

/// The insets of a view timeline's scrollport (`auto` = 0), start and end.
pub type Insets = [Offset; 2];

fn insets(words: &[&str]) -> Option<Insets> {
    let one = |w: &str| {
        if w == "auto" {
            Some(Offset::default())
        } else {
            Offset::parse(w)
        }
    };
    match words {
        [] => Some(Insets::default()),
        [a] => Some([one(a)?; 2]),
        [a, b] => Some([one(a)?, one(b)?]),
        _ => None,
    }
}

/// `view-timeline-inset`, one timeline's.
pub fn parse_insets(text: &str) -> Insets {
    let words: Vec<&str> = text.split_ascii_whitespace().collect();
    insets(&words).unwrap_or_default()
}

/// An `animation-timeline` other than `auto`.
#[derive(Clone, Debug, PartialEq)]
pub enum Timeline {
    /// `none`: the animation never runs.
    None,
    Scroll(Scroller, Axis),
    View(Axis, Insets),
    /// A `scroll-timeline-name` or `view-timeline-name`.
    Named(Arc<str>),
}

impl Timeline {
    /// `None` for `auto` (the document's clock).
    pub fn parse(text: &str) -> Option<Timeline> {
        if text.starts_with("--") {
            return Some(Timeline::Named(text.into()));
        }
        let Some((name, args)) = text.strip_suffix(')').and_then(|t| t.split_once('(')) else {
            return (text == "none").then_some(Timeline::None);
        };
        let (mut axis, mut scroller, mut rest) = (Axis::default(), Scroller::default(), Vec::new());
        for word in args.split_ascii_whitespace() {
            if let Some(a) = Axis::parse(word) {
                axis = a;
            } else {
                match word {
                    "nearest" => scroller = Scroller::Nearest,
                    "root" => scroller = Scroller::Root,
                    "self" => scroller = Scroller::Itself,
                    word => rest.push(word),
                }
            }
        }
        match name {
            "scroll" if rest.is_empty() => Some(Timeline::Scroll(scroller, axis)),
            "view" => Some(Timeline::View(axis, insets(&rest)?)),
            _ => None,
        }
    }
}

/// A named part of a view timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Cover,
    Contain,
    Entry,
    Exit,
    EntryCrossing,
    ExitCrossing,
}

/// One end of an `animation-range`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    /// `None`: the whole timeline.
    pub phase: Option<Phase>,
    pub at: Offset,
}

impl Edge {
    /// `animation-range-start` (`end`: `-end`), one animation's.
    pub fn parse(text: &str, end: bool) -> Edge {
        let mut words = text.split_ascii_whitespace();
        let mut edge = Edge {
            phase: None,
            at: Offset {
                px: 0.0,
                percent: f32::from(u8::from(end)),
            },
        };
        for word in words.by_ref().take(2) {
            edge.phase = match word {
                "cover" => Some(Phase::Cover),
                "contain" => Some(Phase::Contain),
                "entry" => Some(Phase::Entry),
                "exit" => Some(Phase::Exit),
                "entry-crossing" => Some(Phase::EntryCrossing),
                "exit-crossing" => Some(Phase::ExitCrossing),
                word => {
                    edge.at = Offset::parse(word).unwrap_or(edge.at);
                    edge.phase
                }
            };
        }
        edge
    }
}

/// What drives an animation instead of the clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub timeline: Timeline,
    pub start: Edge,
    pub end: Edge,
}

impl Drive {
    /// Where the scroll offset `offset` of a `length` long scroll range is
    /// between the two edges (0 to 1; outside them less or more).
    pub fn along_scroll(&self, offset: f32, length: f32) -> Option<f32> {
        if length <= 0.0 {
            return None;
        }
        Some(between(
            offset,
            self.start.at.of(length),
            self.end.at.of(length),
        ))
    }

    /// The same for a subject from `start` to `end` in the scrolled content,
    /// seen through `view` px less the insets.
    pub fn along_view(&self, offset: f32, subject: (f32, f32), view: f32, insets: Insets) -> f32 {
        let at = |edge| view_edge(edge, subject, view, insets);
        between(offset, at(self.start), at(self.end))
    }
}

/// The scroll offset at which a subject (see [`Drive::along_view`]) is at
/// `edge`.
fn view_edge(edge: Edge, (start, end): (f32, f32), view: f32, insets: Insets) -> f32 {
    let (near, far) = (insets[0].of(view), view - insets[1].of(view));
    // Offsets at which the subject's edges meet the scrollport's.
    let (enters, entered) = (start - far, end - far);
    let (leaves, left) = (start - near, end - near);
    let (full, full_end) = (leaves.min(entered), leaves.max(entered));
    let (a, b) = match edge.phase {
        None | Some(Phase::Cover) => (enters, left),
        Some(Phase::Contain) => (full, full_end),
        Some(Phase::Entry) => (enters, full),
        Some(Phase::Exit) => (full_end, left),
        Some(Phase::EntryCrossing) => (enters, entered),
        Some(Phase::ExitCrossing) => (leaves, left),
    };
    a + edge.at.of(b - a)
}

/// Where a `ScrollTimeline` or `ViewTimeline` is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub offset: f32,
    /// How far the container scrolls.
    pub range: f32,
    /// The subject from its start to its end, the scrollport and its insets.
    pub view: Option<((f32, f32), f32, Insets)>,
}

impl Position {
    /// The scroll offset at `edge`.
    pub fn at(&self, edge: Edge) -> f32 {
        match self.view {
            Some((subject, view, insets)) => view_edge(edge, subject, view, insets),
            None => edge.at.of(self.range),
        }
    }
}

/// What a scroll timeline watches, found out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Watched {
    /// The scroll container (`None`: the viewport).
    pub source: Option<NodeId>,
    pub axis: Axis,
    /// The element of a view timeline.
    pub view: Option<(NodeId, Insets)>,
}

fn between(v: f32, start: f32, end: f32) -> f32 {
    if end > start {
        (v - start) / (end - start)
    } else if v < start {
        -1.0
    } else {
        2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(timeline: &str, start: &str, end: &str) -> Drive {
        Drive {
            timeline: Timeline::parse(timeline).unwrap(),
            start: Edge::parse(start, false),
            end: Edge::parse(end, true),
        }
    }

    #[test]
    fn timelines_parse() {
        let t = |s| Timeline::parse(s);
        assert_eq!(t("auto"), None);
        assert_eq!(
            t("scroll()"),
            Some(Timeline::Scroll(Scroller::Nearest, Axis::Vertical))
        );
        assert_eq!(
            t("scroll(inline root)"),
            Some(Timeline::Scroll(Scroller::Root, Axis::Horizontal))
        );
        let Some(Timeline::View(Axis::Vertical, [a, b])) = t("view(10% 20px)") else {
            panic!()
        };
        assert_eq!((a.percent, b.px), (0.1, 20.0));
        assert_eq!(t("--x"), Some(Timeline::Named("--x".into())));
    }

    /// A 100 px subject at 1000 px in a 500 px view.
    #[test]
    fn view_ranges() {
        let at = |start, end, offset| {
            drive("view()", start, end).along_view(
                offset,
                (1000.0, 1100.0),
                500.0,
                Insets::default(),
            )
        };
        assert_eq!(at("normal", "normal", 500.0), 0.0);
        assert_eq!(at("normal", "normal", 1100.0), 1.0);
        assert_eq!(at("entry", "entry", 550.0), 0.5);
        assert_eq!(at("exit", "exit", 1050.0), 0.5);
        assert_eq!(at("contain", "contain", 800.0), 0.5);
        assert_eq!(at("entry 0%", "cover 50%", 650.0), 0.5);
        assert!(at("entry", "entry", 400.0) < 0.0 && at("entry", "entry", 700.0) > 1.0);
        assert_eq!(
            drive("scroll()", "20%", "100%").along_scroll(60.0, 100.0),
            Some(0.5)
        );
        assert_eq!(
            drive("scroll()", "normal", "normal").along_scroll(0.0, 0.0),
            None
        );
    }
}
