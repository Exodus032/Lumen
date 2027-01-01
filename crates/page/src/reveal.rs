//! The boxes of what a closed `<details>` or `content-visibility: hidden`
//! hides: Chrome tells scripts their places and sizes as if they were shown,
//! below what is. They are laid out only when a script asks, in a tree of
//! their own, and nothing else sees that.

use std::sync::Arc;

use lumen_common::dom::NodeId;
use lumen_common::geom::{Edges, Point, Rect};
use lumen_common::layout::{GeometryTables, LayoutInput, LayoutTree};
use lumen_common::script::ScriptHost;
use lumen_common::style::{
    BoxSizing, ComputedStyle, Contain, Containment, Display, Float, LengthPercentageAuto, Position,
    StyleMap,
};

use crate::state::{DocState, PSEUDOS};

/// What one element hides, laid out.
pub(crate) struct Revealed {
    by: NodeId,
    /// Of the layout it was made beside, and the box of `by` in that.
    epoch: u64,
    place: Rect,
    styles: StyleMap,
    layout: LayoutTree,
    geometry: GeometryTables,
}

impl DocState {
    /// The innermost element that hides `node`, which has boxes itself.
    pub(crate) fn concealer(&self, node: NodeId) -> Option<NodeId> {
        let mut child = node;
        while let Some(parent) = self.doc.flat_parent(child) {
            let skips = |s: &Arc<ComputedStyle>| s.containment.skips_contents;
            if self.doc.in_closed_details(child) || self.styles.get(parent).is_some_and(skips) {
                return Some(parent);
            }
            child = parent;
        }
        None
    }

    /// What `ask` finds out about the hidden `node` if it is laid out;
    /// `None`: nothing hides it. Styles and layout must be up to date.
    pub(crate) fn revealed<R>(
        &mut self,
        node: NodeId,
        ask: impl FnOnce(&mut DocState) -> Option<R>,
    ) -> Option<R> {
        if self.revealing {
            return None;
        }
        let by = self.concealer(node)?;
        let place = self.layout_box(by)?;
        let fits = |r: &Revealed| (r.by, r.epoch) == (by, self.layout_epoch) && r.place == place;
        let mut shown = match self.revealed.take().filter(|r| fits(r)) {
            Some(r) => r,
            None => Box::new(self.lay_out_hidden(by, place)?),
        };
        self.exchange(&mut shown);
        self.revealing = true;
        let found = ask(self);
        self.revealing = false;
        self.exchange(&mut shown);
        self.revealed = Some(shown);
        found
    }

    /// How far `by`, which hides `node`, is painted from where it was laid
    /// out (scrolled or moved by `transform`).
    pub(crate) fn concealer_moved(&mut self, node: NodeId) -> Point {
        let Some(by) = self.concealer(node) else {
            return Point::ZERO;
        };
        match (self.layout_rects(by).first(), self.layout_box(by)) {
            (Some(shown), Some(own)) => Point::new(shown.x - own.x, shown.y - own.y),
            _ => Point::ZERO,
        }
    }

    fn exchange(&mut self, r: &mut Revealed) {
        std::mem::swap(&mut self.styles, &mut r.styles);
        std::mem::swap(&mut self.layout, &mut r.layout);
        std::mem::swap(&mut self.geometry, &mut r.geometry);
    }

    /// The style of `node` if nothing hid it.
    fn style_shown(&mut self, node: NodeId) -> Option<Arc<ComputedStyle>> {
        match self.styles.get(node) {
            Some(style) if !self.doc.in_closed_details(node) => Some(style.clone()),
            _ => self.undisplayed_style(node),
        }
    }

    fn lay_out_hidden(&mut self, by: NodeId, place: Rect) -> Option<Revealed> {
        let mut styles = StyleMap::new(self.doc.len());
        // (Lengths in `rem`.)
        if let Some(root) = self.doc.document_element()
            && let Some(style) = self.styles.get(root)
        {
            styles.set(root, style.clone());
        }
        let style = self.style_shown(by)?;
        // Where and as wide as it is, and as high as it gets.
        let auto = LengthPercentageAuto::Auto;
        let px = LengthPercentageAuto::Px;
        styles.set(
            by,
            Arc::new(ComputedStyle {
                display: match style.display {
                    d if d.is_inline_level() => Display::Block,
                    d => d,
                },
                position: Position::Relative,
                float: Float::None,
                inset: Edges::new(px(place.y), auto, auto, px(place.x)),
                margin: Edges::all(px(0.0)),
                box_sizing: BoxSizing::BorderBox,
                width: px(place.width),
                height: auto,
                min_width: auto,
                max_width: auto,
                min_height: auto,
                max_height: auto,
                aspect_ratio: None,
                anchor: None,
                contain: Contain::default(),
                containment: Containment::default(),
                ..(*style).clone()
            }),
        );
        let mut open: Vec<NodeId> = self.doc.flat_children(by).collect();
        while let Some(node) = open.pop() {
            let deeper = self.doc.flat_parent(node) != Some(by);
            if !self.doc.node(node).is_element() || deeper && self.doc.in_closed_details(node) {
                continue;
            }
            let Some(style) = self.style_shown(node) else {
                continue;
            };
            let displayed = style.display != Display::None;
            styles.set(node, style);
            for which in PSEUDOS {
                if let Some(style) = self.styles.pseudo(node, which) {
                    styles.set_pseudo(node, which, style.clone());
                }
            }
            if displayed {
                open.extend(self.doc.flat_children(node));
            }
        }
        let layout = self.services.layout.layout_overlay(
            &LayoutInput {
                document: &self.doc,
                styles: &styles,
                viewport: self.media.viewport,
                text: self.services.text.as_ref(),
                images: &self.images,
                css_images: Some(&self.css_images),
                videos: &self.videos,
            },
            by,
        );
        Some(Revealed {
            by,
            epoch: self.layout_epoch,
            place,
            styles,
            layout,
            geometry: GeometryTables::default(),
        })
    }
}
