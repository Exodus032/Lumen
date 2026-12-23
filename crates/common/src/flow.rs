//! Flow-relative ("logical") directions: `writing-mode` with `direction`
//! (CSS Writing Modes 4, CSS Logical Properties 1).

use crate::style::Direction;

/// `writing-mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

impl WritingMode {
    pub fn from_css(name: &str) -> Option<WritingMode> {
        Some(match name {
            "horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb" => WritingMode::HorizontalTb,
            "vertical-rl" | "tb" | "tb-rl" => WritingMode::VerticalRl,
            "vertical-lr" => WritingMode::VerticalLr,
            "sideways-rl" => WritingMode::SidewaysRl,
            "sideways-lr" => WritingMode::SidewaysLr,
            _ => return None,
        })
    }

    pub fn css_text(self) -> &'static str {
        match self {
            WritingMode::HorizontalTb => "horizontal-tb",
            WritingMode::VerticalRl => "vertical-rl",
            WritingMode::VerticalLr => "vertical-lr",
            WritingMode::SidewaysRl => "sideways-rl",
            WritingMode::SidewaysLr => "sideways-lr",
        }
    }

    /// Lines run from top to bottom or back.
    pub fn is_vertical(self) -> bool {
        self != WritingMode::HorizontalTb
    }
}

/// Physical sides, as indices.
pub const TOP: usize = 0;
pub const RIGHT: usize = 1;
pub const BOTTOM: usize = 2;
pub const LEFT: usize = 3;

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// Where the block and inline directions of a box point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flow {
    pub mode: WritingMode,
    pub direction: Direction,
}

impl Flow {
    /// The physical sides `[block-start, inline-end, block-end,
    /// inline-start]`: those of horizontal left-to-right text are
    /// `[TOP, RIGHT, BOTTOM, LEFT]`.
    pub fn sides(self) -> [usize; 4] {
        let block = match self.mode {
            WritingMode::HorizontalTb => TOP,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => RIGHT,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => LEFT,
        };
        let line_left = match self.mode {
            WritingMode::HorizontalTb => LEFT,
            WritingMode::SidewaysLr => BOTTOM,
            _ => TOP,
        };
        let inline = match self.direction {
            Direction::Ltr => line_left,
            Direction::Rtl => (line_left + 2) % 4,
        };
        [block, (inline + 2) % 4, (block + 2) % 4, inline]
    }

    /// The corner (clockwise from the top left one) where the corner
    /// `corner` of horizontal left-to-right text is.
    pub fn corner(self, corner: usize) -> usize {
        let s = self.sides();
        // Corner `c` lies between sides `c - 1` and `c`.
        let (a, b) = (s[(corner + 3) % 4], s[corner % 4]);
        match (a.min(b), a.max(b)) {
            (TOP, LEFT) => 0,
            (TOP, _) => 1,
            (RIGHT, _) => 2,
            _ => 3,
        }
    }

    /// The physical property a flow-relative longhand (or axis keyword
    /// property) sets; `None` for other properties.
    pub fn physical_name(self, name: &str) -> Option<String> {
        let side_of = |word: &str| -> Option<usize> {
            let at = match word {
                "block-start" => 0,
                "inline-end" => 1,
                "block-end" => 2,
                "inline-start" => 3,
                _ => return None,
            };
            Some(self.sides()[at])
        };
        for prefix in ["margin-", "padding-"] {
            if let Some(side) = name.strip_prefix(prefix).and_then(side_of) {
                return Some(format!("{prefix}{}", SIDES[side]));
            }
        }
        if let Some(side) = name.strip_prefix("inset-").and_then(side_of) {
            return Some(SIDES[side].to_owned());
        }
        if let Some(rest) = name.strip_prefix("border-") {
            if let Some((word, what)) = rest.rsplit_once('-')
                && matches!(what, "width" | "style" | "color")
                && let Some(side) = side_of(word)
            {
                return Some(format!("border-{}-{what}", SIDES[side]));
            }
            let corner = match rest {
                "start-start-radius" => 0,
                "start-end-radius" => 1,
                "end-end-radius" => 2,
                "end-start-radius" => 3,
                _ => return None,
            };
            let names = ["top-left", "top-right", "bottom-right", "bottom-left"];
            return Some(format!("border-{}-radius", names[self.corner(corner)]));
        }
        let vertical = self.mode.is_vertical();
        for (prefix, inline, block) in [
            ("", "inline-size", "block-size"),
            ("min-", "inline-size", "block-size"),
            ("max-", "inline-size", "block-size"),
            ("overflow-", "inline", "block"),
            ("overscroll-behavior-", "inline", "block"),
        ] {
            let Some(rest) = name.strip_prefix(prefix) else {
                continue;
            };
            let x = match rest {
                r if r == inline => !vertical,
                r if r == block => vertical,
                _ => continue,
            };
            let axis = match (prefix.starts_with("over"), x) {
                (true, true) => "x",
                (true, false) => "y",
                (false, true) => "width",
                (false, false) => "height",
            };
            return Some(format!("{prefix}{axis}"));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_names_follow_the_text() {
        let name = |mode, direction, name| Flow { mode, direction }.physical_name(name).unwrap();
        use Direction::{Ltr, Rtl};
        use WritingMode::*;
        assert_eq!(
            name(HorizontalTb, Ltr, "margin-inline-start"),
            "margin-left"
        );
        assert_eq!(
            name(HorizontalTb, Rtl, "margin-inline-start"),
            "margin-right"
        );
        assert_eq!(name(VerticalRl, Ltr, "inset-block-start"), "right");
        assert_eq!(
            name(VerticalRl, Rtl, "padding-inline-start"),
            "padding-bottom"
        );
        assert_eq!(
            name(SidewaysLr, Ltr, "border-inline-start-width"),
            "border-bottom-width"
        );
        assert_eq!(name(VerticalLr, Ltr, "max-inline-size"), "max-height");
        assert_eq!(
            name(HorizontalTb, Rtl, "border-start-start-radius"),
            "border-top-right-radius"
        );
        assert_eq!(
            name(VerticalRl, Ltr, "border-start-start-radius"),
            "border-top-right-radius"
        );
        assert_eq!(
            name(VerticalRl, Ltr, "border-start-end-radius"),
            "border-bottom-right-radius"
        );
        assert_eq!(name(VerticalLr, Ltr, "overflow-block"), "overflow-x");
        assert_eq!(Flow::default().physical_name("margin-left"), None);
    }
}
