//! Resize and intersection observers: when they look (in a rendering update
//! whose layout or scrolling can have changed what they see, and never
//! otherwise), what they see of this document's boxes, and where a frame's
//! document is in the tab.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use lumen_common::dom::NodeId;
use lumen_common::msg::EngineCommand;
use lumen_common::sight::{BoxIndex, BoxSizes, FrameSight, Scene, Sight, SightQuery, SightRoot};

use crate::abroad::Word;
use crate::engine::{Content, Engine};
use crate::state::DocState;

/// What a frame and the document around it tell each other about the frame's
/// place in the tab.
#[derive(Default)]
pub(crate) struct FramePlace {
    /// 1: an intersection observer in the frame (or one in it) looks at
    /// something; 2: and minds what covers it.
    wanted: AtomicU8,
    /// `None`: nowhere (not laid out yet, or without a box).
    sight: Mutex<Option<FrameSight>>,
    /// The frame, if it or the document around it is in another process.
    abroad: Option<u32>,
}

impl FramePlace {
    pub fn abroad(frame: u32) -> FramePlace {
        FramePlace {
            abroad: Some(frame),
            ..FramePlace::default()
        }
    }

    /// The frame wants to know this much now: whether that is more.
    fn want(&self, wanted: u8) -> bool {
        let before = self.wanted.swap(wanted, Ordering::Relaxed);
        if let Some(frame) = self.abroad.filter(|_| before != wanted) {
            crate::abroad::say(Word::Wants { frame, wanted });
        }
        before < wanted
    }

    /// The frame, in another process, wants to know this much.
    pub fn is_asked(&self, wanted: u8) {
        self.wanted.store(wanted, Ordering::Relaxed);
    }

    /// The document around the frame, in another process, says where it is.
    pub fn is_told(&self, sight: Option<FrameSight>) {
        *self.sight.lock().unwrap_or_else(|e| e.into_inner()) = sight;
    }

    fn get(&self) -> Option<FrameSight> {
        *self.sight.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether that is news.
    fn set(&self, sight: Option<FrameSight>) -> bool {
        let mut now = self.sight.lock().unwrap_or_else(|e| e.into_inner());
        let news = std::mem::replace(&mut *now, sight) != sight;
        if let Some(to) = self.abroad.filter(|_| news) {
            crate::abroad::say(Word::Placed { to, sight });
        }
        news
    }
}

impl DocState {
    /// `f` with the boxes of `nodes` found.
    fn with_boxes<R>(
        &mut self,
        nodes: impl Iterator<Item = NodeId> + Clone,
        f: impl FnOnce(&mut BoxIndex, &Scene<'_>, &DocState) -> R,
    ) -> R {
        let mut boxes = std::mem::take(&mut self.observed);
        let scene = Scene {
            document: &self.doc,
            tree: &self.layout,
            styles: &self.styles,
            geometry: &self.geometry,
            scroll: self.viewport.scroll,
            viewport: self.viewport.size,
            device_pixel_ratio: self.viewport.device_pixel_ratio,
            frame: self.sight,
        };
        boxes.find(self.layout_epoch, &scene, nodes);
        let out = f(&mut boxes, &scene, self);
        self.observed = boxes;
        out
    }

    pub(crate) fn observed_sizes(&mut self, nodes: &[NodeId]) -> Vec<BoxSizes> {
        self.update_style_query();
        self.flush_layout();
        self.with_boxes(nodes.iter().copied(), |boxes, scene, _| {
            nodes.iter().map(|&n| boxes.sizes(scene, n)).collect()
        })
    }

    pub(crate) fn observed_sights(&mut self, query: &SightQuery<'_>) -> Vec<Sight> {
        let root = match query.root {
            SightRoot::Element(node) => Some(node),
            SightRoot::Tab | SightRoot::Document => None,
        };
        let nodes = query.targets.iter().map(|t| t.node).chain(root);
        self.with_boxes(nodes, |boxes, scene, st| {
            boxes.sights(scene, query, |node| {
                st.rects_now(node).into_iter().reduce(|a, b| a.union(&b))
            })
        })
    }

    fn frame_sight(
        &mut self,
        element: NodeId,
        same_origin: bool,
        cover: bool,
    ) -> Option<FrameSight> {
        self.with_boxes(std::iter::once(element), |boxes, scene, _| {
            boxes.frame(scene, element, same_origin, cover)
        })
    }
}

impl Engine {
    /// When observers have to look next, if they do.
    pub(crate) fn observers_due(&self, paints: bool) -> Option<Instant> {
        let Content::Page(page) = &self.content else {
            return None;
        };
        let script = page.script.as_ref()?;
        let sizes = self.renders();
        script.borrow().observers_due(paints, sizes, self.placed())
    }

    /// Whether anything of the document can be in view or not: one in a frame
    /// without a box is nowhere.
    fn placed(&self) -> bool {
        self.frame_parent.is_none() || self.state().is_some_and(|s| s.borrow().sight.is_some())
    }

    /// Observers of a frame out of view, which is not laid out any more, are
    /// told that it is.
    pub(crate) fn watch_out_of_view(&mut self) {
        self.observed_at = Some(Instant::now());
        if let Some(script) = self.script_rc() {
            script.borrow_mut().observe_sights();
        }
    }

    /// The steps between layout and paint: the sizes, then, in the layout
    /// their callbacks leave, the places.
    pub(crate) fn run_observers(&mut self) {
        let counted = lumen_common::tally::start();
        self.observed_at = Some(Instant::now());
        let Content::Page(page) = &self.content else {
            return;
        };
        let (state, Some(script)) = (page.state.clone(), page.script.clone()) else {
            return;
        };
        script.borrow_mut().observe_sizes();
        {
            let mut st = state.borrow_mut();
            if st.needs_update() {
                st.update_style();
                st.flush_layout();
            }
        }
        if self.placed() {
            script.borrow_mut().observe_sights();
        }
        lumen_common::tally::add(counted, 1, || "observers".to_owned());
    }

    /// Tell the frames whose observers ask where they are, and hear from the
    /// document around this one.
    pub(crate) fn place_frames(&mut self) {
        let Some(state) = self.state() else { return };
        let (places, covers) = match &self.content {
            Content::Page(page) => page
                .script
                .as_ref()
                .map_or((false, false), |s| s.borrow().watches_places()),
            _ => (false, false),
        };
        let mut wanted = u8::from(places) + u8::from(covers);
        for slot in &self.frames {
            if let Some(rt) = &slot.runtime {
                wanted = wanted.max(rt.place.wanted.load(Ordering::Relaxed));
            }
        }
        if let Some(parent) = &self.frame_parent
            && parent.place.want(wanted)
        {
            parent.wake.wake();
        }
        if wanted == 0 {
            return;
        }
        let mut st = state.borrow_mut();
        if !self.painted || st.needs_update() {
            return;
        }
        let places = st.geometry_epoch;
        let own = st.doc.origin();
        for slot in &mut self.frames {
            let Some(rt) = &slot.runtime else { continue };
            let wanted = rt.place.wanted.load(Ordering::Relaxed);
            // (What covers a frame may change with every picture.)
            let at = (places, wanted, if wanted > 1 { self.generation } else { 0 });
            if wanted == 0 || slot.placed.replace(at) == Some(at) {
                continue;
            }
            let same = slot.shows(&own);
            let sight = st.frame_sight(slot.element, same, wanted > 1);
            if rt.place.set(sight) {
                let _ = rt.commands.send(EngineCommand::Wake);
            }
        }
    }

    /// Where the document around this one says it is.
    pub(crate) fn find_place(&mut self) {
        if let Some(parent) = &self.frame_parent
            && parent.place.wanted.load(Ordering::Relaxed) > 0
            && let Some(state) = self.state()
        {
            let sight = parent.place.get();
            let mut st = state.borrow_mut();
            if st.sight != sight {
                st.sight = sight;
                st.geometry_epoch += 1;
            }
        }
    }
}
