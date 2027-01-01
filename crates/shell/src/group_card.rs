//! The card with the name and color of a group of tabs: its state and
//! geometry. `app_groups` has it in the window, `chrome::build_group_card`
//! draws it.

use lumen_common::{Point, Rect};

use crate::omnibox::Omnibox;
use crate::tabs::{GroupColor, GroupId};

const PAD: f32 = 16.0;
const FIELD_H: f32 = 32.0;
pub const DOT: f32 = 20.0;
const DOT_GAP: f32 = 8.0;

/// A part of the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardPart {
    Name,
    Color(usize),
    Body,
}

/// The card with a group's name and color: what is chosen there counts at
/// once, Escape takes it back.
#[derive(Debug)]
pub struct Card {
    pub group: GroupId,
    pub name: Omnibox,
    pub color: GroupColor,
    pub before: (String, GroupColor),
    /// The arrows choose a color, instead of writing the name.
    pub on_colors: bool,
    pub hover: Option<CardPart>,
    pub pressed: Option<CardPart>,
}

/// Where its parts are (window CSS px).
#[derive(Clone, Debug, PartialEq)]
pub struct CardLayout {
    pub rect: Rect,
    pub field: Rect,
    pub dots: Vec<Rect>,
}

impl Card {
    pub fn new(group: GroupId, name: &str, color: GroupColor) -> Card {
        let mut field = Omnibox::new();
        field.focus(name);
        Card {
            group,
            name: field,
            color,
            before: (name.to_owned(), color),
            on_colors: false,
            hover: None,
            pressed: None,
        }
    }
}

impl CardLayout {
    /// Below `label` of the group, in a window `width` wide.
    pub fn new(label: Rect, width: f32) -> CardLayout {
        let n = GroupColor::ALL.len() as f32;
        let inner = n * DOT + (n - 1.0) * DOT_GAP;
        let w = inner + 2.0 * PAD;
        let x = label.x.min(width - w - 8.0).max(8.0).round();
        let y = (label.max_y() + 8.0).round();
        let field = Rect::new(x + PAD, y + PAD, inner, FIELD_H);
        let dot = |i: usize| {
            let x = field.x + i as f32 * (DOT + DOT_GAP);
            Rect::new(x, field.max_y() + 12.0, DOT, DOT)
        };
        CardLayout {
            rect: Rect::new(x, y, w, FIELD_H + 12.0 + DOT + 2.0 * PAD),
            field,
            dots: (0..GroupColor::ALL.len()).map(dot).collect(),
        }
    }

    /// Where the text of the field is.
    pub fn text(&self) -> Rect {
        let f = self.field;
        Rect::new(f.x + 8.0, f.y, f.width - 16.0, f.height)
    }

    pub fn hit(&self, p: Point) -> Option<CardPart> {
        let near = |r: &Rect| {
            let g = DOT_GAP / 2.0;
            Rect::new(r.x - g, r.y - g, r.width + 2.0 * g, r.height + 2.0 * g).contains(p)
        };
        Some(if !self.rect.contains(p) {
            return None;
        } else if self.field.contains(p) {
            CardPart::Name
        } else if let Some(i) = self.dots.iter().position(near) {
            CardPart::Color(i)
        } else {
            CardPart::Body
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_in_the_window() {
        let label = |x| Rect::new(x, 11.0, 40.0, 20.0);
        for x in [-30.0, 50.0, 900.0] {
            let l = CardLayout::new(label(x), 960.0);
            assert!(l.rect.x >= 8.0 && l.rect.max_x() <= 952.0);
            assert!(l.dots.iter().all(|d| l.rect.contains(Point::new(d.x, d.y))));
            let last = l.dots[l.dots.len() - 1];
            assert_eq!(last.max_x(), l.field.max_x());
            let at = Point::new(last.x + 3.0, last.y + 3.0);
            assert_eq!(l.hit(at), Some(CardPart::Color(7)));
            let at = Point::new(l.field.x + 3.0, l.field.y + 3.0);
            assert_eq!(l.hit(at), Some(CardPart::Name));
            assert_eq!(l.hit(Point::new(l.rect.x - 1.0, l.rect.y)), None);
        }
    }
}
