//! `<img loading=lazy>`: fetched once it comes near the viewport.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::style::Position;

use crate::engine::Engine;
use crate::state::DocState;

/// How far from the viewport they load: Chrome's distance on a fast
/// connection.
const MARGIN: f32 = 1250.0;
/// How long a print waits for images.
const PRINT_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct LazyImages {
    waiting: BTreeSet<NodeId>,
    /// Came near: they may load.
    near: BTreeSet<NodeId>,
    /// The layout, scroll position and viewport of the last look.
    seen: Option<(u64, Point, Size, usize)>,
}

impl LazyImages {
    /// Boxes moved: look at all of them again.
    pub(crate) fn moved(&mut self) {
        self.seen = None;
    }

    pub(crate) fn waits_for(&self, any: impl Fn(NodeId) -> bool) -> bool {
        self.waiting.iter().any(|&img| any(img))
    }

    pub(crate) fn forget(&mut self, node: NodeId) {
        self.waiting.remove(&node);
        self.near.remove(&node);
    }
}

impl DocState {
    /// Whether the lazy image has to wait; it is looked at again after
    /// layouts and scrolling. Without script there is no waiting (HTML), nor
    /// for a print.
    pub(crate) fn defer_image(&mut self, img: NodeId) -> bool {
        if !self.scripting || self.viewport.print || self.lazy_images.near.remove(&img) {
            return false;
        }
        self.lazy_images.waiting.insert(img);
        true
    }

    /// Brings the style up to date and waits for the images: paper shows
    /// the lazy ones too, wherever they are.
    pub(crate) fn load_images_for_print(&mut self) {
        let waiting = std::mem::take(&mut self.lazy_images.waiting);
        self.image_checks.extend(waiting);
        self.update_style();
        let started = Instant::now();
        while self.loader.pending_images() > 0
            && !self.cmds.cancel_pending()
            && started.elapsed() < PRINT_WAIT
        {
            std::thread::sleep(Duration::from_millis(5));
            self.poll_loader();
        }
        self.update_style();
    }

    /// Let the images near the viewport load. Whether there are any.
    fn wake_lazy_images(&mut self) -> bool {
        let lazy = &self.lazy_images;
        if lazy.waiting.is_empty() || self.needs_update() || !self.viewport.visible {
            return false;
        }
        let (scroll, size) = (self.viewport.scroll, self.viewport.size);
        let key = (self.layout_epoch, scroll, size, lazy.waiting.len());
        if lazy.seen == Some(key) {
            return false;
        }
        let near = self.near_images(&Rect::new(
            scroll.x - MARGIN,
            scroll.y - MARGIN,
            size.width + 2.0 * MARGIN,
            size.height + 2.0 * MARGIN,
        ));
        for img in &near {
            self.lazy_images.waiting.remove(img);
        }
        let any = !near.is_empty();
        self.image_checks.extend(near.iter().copied());
        self.lazy_images.near.extend(near);
        self.lazy_images.seen = Some((key.0, key.1, key.2, self.lazy_images.waiting.len()));
        any
    }

    /// The waiting images painted in or at `area` (document px).
    /// What a fixed or sticky position keeps in view counts as a whole.
    fn near_images(&self, area: &Rect) -> Vec<NodeId> {
        let waiting = &self.lazy_images.waiting;
        // (An image is empty until it is in.)
        let within = |r: &Rect| {
            r.y <= area.max_y() && r.max_y() >= area.y && r.x <= area.max_x() && r.max_x() >= area.x
        };
        let mut near = Vec::new();
        let mut whole = 0;
        for (i, f) in self.layout.fragments.iter().enumerate() {
            if let Some(node) = f.node
                && waiting.contains(&node)
                && (i < whole || within(&self.layout.painted_rect_in(i, &self.geometry)))
            {
                near.push(node);
            }
            if i >= whole && matches!(f.style.position, Position::Fixed | Position::Sticky) {
                whole = self.layout.subtree_end(i);
            }
        }
        near.sort_unstable();
        near.dedup();
        near
    }
}

impl Engine {
    /// Start loading the lazy images that came near the viewport.
    pub(crate) fn wake_lazy_images(&mut self) {
        if let Some(state) = self.state() {
            let mut st = state.borrow_mut();
            if st.wake_lazy_images() {
                st.update_style();
            }
        }
    }
}
