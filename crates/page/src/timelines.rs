//! Where scroll-driven animations are on their timelines
//! ([`lumen_common::timeline`]): positions of scroll containers and of the
//! elements seen through them, from the last layout.

use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::style::DrivenAnimation;
use lumen_common::timeline::{Axis, Insets, Position, Scroller, Timeline, Watched, parse_insets};

use crate::state::DocState;

impl DocState {
    /// Bring the scroll-driven animations to the current scroll offsets.
    /// `true` when that changed some style.
    pub(crate) fn update_timelines(&mut self) -> bool {
        let driven = self.services.style.driven_animations(&self.styles);
        self.scroll_driven = !driven.is_empty();
        if driven.is_empty() {
            return false;
        }
        let positions: Vec<Option<f32>> = driven.iter().map(|d| self.position_of(d)).collect();
        let changed =
            self.services
                .style
                .set_animation_positions(&mut self.styles, &driven, &positions);
        if changed.is_empty() {
            return false;
        }
        self.tick_motion(Some(&changed));
        true
    }

    /// How far animation `d` is; `None` when its timeline is inactive.
    fn position_of(&self, d: &DrivenAnimation) -> Option<f32> {
        let at = self.timeline_position(&self.watched(d.node, &d.drive.timeline)?)?;
        match at.view {
            Some((subject, view, insets)) => {
                Some(d.drive.along_view(at.offset, subject, view, insets))
            }
            None => d.drive.along_scroll(at.offset, at.range),
        }
    }

    /// What `timeline` watches for an animation of `node`.
    pub(crate) fn watched(&self, node: NodeId, timeline: &Timeline) -> Option<Watched> {
        let (source, axis, view) = match timeline {
            Timeline::None => return None,
            Timeline::Scroll(scroller, axis) => {
                let source = match scroller {
                    Scroller::Root => None,
                    Scroller::Itself => Some(node),
                    Scroller::Nearest => self.scroller_of(node),
                };
                (source, *axis, None)
            }
            Timeline::View(axis, insets) => (self.scroller_of(node), *axis, Some((node, *insets))),
            Timeline::Named(name) => self.named_timeline(node, name)?,
        };
        Some(Watched { source, axis, view })
    }

    /// Where a timeline is; `None` when it is inactive.
    pub(crate) fn timeline_position(&self, watched: &Watched) -> Option<Position> {
        let axis = watched.axis;
        let along = |r: &Rect| match axis {
            Axis::Vertical => (r.y, r.max_y()),
            Axis::Horizontal => (r.x, r.max_x()),
        };
        let pick = |x: f32, y: f32| if axis == Axis::Vertical { y } else { x };
        // The scrollport (content coordinates at offset 0), the offset and
        // how far it goes.
        let (port, offset, range) = match watched.source {
            None => {
                let size = self.viewport.size;
                let scroll = self.layout.scroll.document;
                let all = self.layout.document_size;
                (
                    Rect::new(0.0, 0.0, size.width, size.height),
                    pick(scroll.x, scroll.y),
                    pick(all.width - size.width, all.height - size.height),
                )
            }
            Some(el) => {
                let range = self.layout.scroll_range(el)?;
                let offset = self.layout.scroll.offset(el);
                let port = self.layout.first_fragment_for(el)?.padding_box();
                (port, pick(offset.x, offset.y), pick(range.x, range.y))
            }
        };
        let view = match watched.view {
            Some((subject, insets)) => {
                let (start, end) = along(&self.raw_rect(subject)?);
                let (from, to) = along(&port);
                Some(((start - from, end - from), to - from, insets))
            }
            None => None,
        };
        Some(Position {
            offset,
            range,
            view,
        })
    }

    /// The nearest scroll container around `el` (`None`: the viewport).
    pub(crate) fn scroller_of(&self, el: NodeId) -> Option<NodeId> {
        self.around(el)
            .skip(1)
            .find(|a| self.layout.scroll_overflow.contains_key(a))
    }

    /// `el` and its ancestors in the flat tree.
    fn around(&self, el: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(Some(el), |&n| self.doc.flat_parent(n))
    }

    /// The timeline `name` as `el` sees it: its own or the nearest
    /// ancestor's, or one below an ancestor that declares it in
    /// `timeline-scope`.
    #[allow(clippy::type_complexity)]
    fn named_timeline(
        &self,
        el: NodeId,
        name: &str,
    ) -> Option<(Option<NodeId>, Axis, Option<(NodeId, Insets)>)> {
        let item = |n: NodeId, prop: &str, k: usize| -> Option<String> {
            let text = self.styles.get(n)?.property_text(prop)?;
            let list: Vec<&str> = text.split(',').map(str::trim).collect();
            Some((*list.get(k % list.len())?).to_owned())
        };
        let index = |n: NodeId, prop: &str| {
            let text = self.styles.get(n)?.property_text(prop)?;
            text.split(',').position(|t| t.trim() == name)
        };
        let axis = |n: NodeId, prop: &str, k: usize| {
            item(n, prop, k)
                .and_then(|t| Axis::parse(&t))
                .unwrap_or_default()
        };
        let declared = |n: NodeId| {
            if let Some(k) = index(n, "scroll-timeline-name") {
                return Some((Some(n), axis(n, "scroll-timeline-axis", k), None));
            }
            let k = index(n, "view-timeline-name")?;
            let insets = item(n, "view-timeline-inset", k);
            let insets = insets.map_or_else(Insets::default, |t| parse_insets(&t));
            let axis = axis(n, "view-timeline-axis", k);
            Some((self.scroller_of(n), axis, Some((n, insets))))
        };
        self.around(el).find_map(declared).or_else(|| {
            let scope = self
                .around(el)
                .find(|&n| index(n, "timeline-scope").is_some())?;
            self.doc
                .descendants(scope)
                .filter(|&n| self.doc.element(n).is_some())
                .find_map(declared)
        })
    }
}
