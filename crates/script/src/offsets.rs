//! `offsetParent`, `offsetLeft`/`Top`, `offsetWidth`/`Height` (CSSOM View
//! §7) and the origin of a mouse event's `offsetX`/`Y`: layout geometry,
//! before transforms and scrolling.

use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::style::{ComputedStyle, Display, Position};

use crate::shared::Shared;

/// Absolutely positioned descendants have this box as containing block.
fn contains_positioned(s: &ComputedStyle) -> bool {
    s.position != Position::Static
        || s.transform.is_some()
        || s.transform_matrix.is_some()
        || !s.filter.is_empty()
}

pub(crate) struct Offsets {
    pub parent: Option<NodeId>,
    /// The border box relative to the parent's padding box (to the
    /// document for `<body>` and without a parent).
    pub rect: Rect,
}

/// `None`: not rendered.
pub(crate) fn offsets(sh: &Shared, id: NodeId) -> Option<Offsets> {
    let (rect, _) = sh.host.borrow_mut().offset_box(id)?;
    let style = |n: NodeId| sh.host.borrow_mut().computed_style(n, None);
    let (body, root) = sh.with_doc(|d| (d.body(), d.document_element()));
    if Some(id) == body || Some(id) == root {
        return Some(Offsets { parent: None, rect });
    }
    let position = style(id)?.position;
    let fixed = position == Position::Fixed;
    let mut at = sh.with_doc(|d| d.node(id).parent());
    while let Some(n) = at {
        let is = |names: &[&str]| {
            sh.with_doc(|d| {
                d.element(n)
                    .is_some_and(|e| names.iter().any(|t| e.is(t)))
            })
        };
        if is(&["body"]) && !fixed {
            return Some(Offsets { parent: Some(n), rect });
        }
        let found = match style(n) {
            Some(s) if fixed => s.transform.is_some() || s.transform_matrix.is_some(),
            Some(s) => {
                s.display != Display::Contents && contains_positioned(&s)
                    || (position == Position::Static && is(&["td", "th", "table"]))
            }
            None => false,
        };
        let parent = found.then(|| sh.host.borrow_mut().offset_box(n)).flatten();
        if let Some((_, padding)) = parent {
            return Some(Offsets {
                parent: Some(n),
                rect: Rect::new(
                    rect.x - padding.x,
                    rect.y - padding.y,
                    rect.width,
                    rect.height,
                ),
            });
        }
        at = sh.with_doc(|d| d.node(n).parent());
    }
    Some(Offsets { parent: None, rect })
}
