//! A document's canvas surfaces: the element→handle map, the painting
//! snapshot (a canvas is a replaced element showing the latest bitmap), and
//! the bridge to the process-wide [`CanvasService`](lumen_common::canvas::CanvasService).
//!
//! Script records a context's drawing into the service directly; the page
//! only notices a changed surface through [`CanvasService::revision`] during
//! the rendering update, snapshots it into [`DocState::images`] (so layout
//! and paint treat it exactly like an `<img>`) and marks the frame dirty.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use lumen_common::canvas::{ElementImage, ElementPixels};
use lumen_common::display::Repaint;
use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::layout::FragmentKind;
use lumen_common::script::ScriptHost;
use lumen_common::tracks::{PixelFormat, VideoFrame};

use crate::images;
use crate::state::DocState;

/// One canvas element's surface. `revision` is the service revision the last
/// snapshot was taken at (`u64::MAX` = snapshot pending).
pub(crate) struct CanvasEntry {
    pub handle: u32,
    pub alpha: bool,
    pub revision: u64,
}

impl DocState {
    /// Every canvas by its surface: whether any of it shows in `view` (of
    /// the document), `None` when it is not in the document.
    pub(crate) fn canvas_views(&mut self, view: Rect) -> Vec<(u32, Option<bool>)> {
        let canvases: Vec<_> = self.canvases.iter().map(|(n, e)| (*n, e.handle)).collect();
        canvases
            .into_iter()
            .map(|(node, handle)| {
                let connected = self.doc.is_connected(node);
                (handle, connected.then(|| self.shows_in(node, view)))
            })
            .collect()
    }

    /// [`Self::shows_in`] for a frame: one without any area counts as shown
    /// wherever it is (Chromium keeps such frames running), one without a box
    /// does not.
    pub(crate) fn frame_shows(&mut self, node: NodeId, view: Rect) -> bool {
        let boxes = self.layout_rects(node);
        if boxes.is_empty() {
            return false;
        }
        boxes.iter().all(|r| r.width <= 0.0 || r.height <= 0.0) || self.shows_in(node, view)
    }

    /// Whether a box of `node` is inside `view` and all scroll containers
    /// around it.
    fn shows_in(&mut self, node: NodeId, view: Rect) -> bool {
        let boxes = self.layout_rects(node);
        let Some(area) = boxes.into_iter().reduce(|a, b| a.union(&b)) else {
            return false;
        };
        let mut area = area.intersection(&view);
        let mut parent = self.doc.flat_parent(node);
        while let (Some(rect), Some(p)) = (area, parent) {
            if self.layout.scroll_overflow.contains_key(&p) {
                let clip = self.layout_rects(p).into_iter().reduce(|a, b| a.union(&b));
                area = clip.and_then(|clip| rect.intersection(&clip));
            }
            parent = self.doc.flat_parent(p);
        }
        area.is_some_and(|r| r.width > 0.0 && r.height > 0.0)
    }

    /// The canvas element's surface, created at its bitmap size on first use.
    pub(crate) fn canvas_element(
        &mut self,
        element: NodeId,
        width: u32,
        height: u32,
        alpha: bool,
    ) -> Option<u32> {
        if let Some(entry) = self.canvases.get(&element) {
            if entry.alpha == alpha {
                return Some(entry.handle);
            }
            // A `drawImage`/`createPattern` use created the default
            // (opaque-capable) surface before `getContext({alpha: false})`;
            // the context's option wins and replaces the bitmap.
            let old = entry.handle;
            self.services.canvas.release(old);
            let handle = self.services.canvas.create(width, height, alpha)?;
            self.canvases.insert(
                element,
                CanvasEntry {
                    handle,
                    alpha,
                    revision: u64::MAX,
                },
            );
            self.repaint_all();
            return Some(handle);
        }
        let handle = self.services.canvas.create(width, height, alpha)?;
        self.canvases.insert(
            element,
            CanvasEntry {
                handle,
                alpha,
                revision: u64::MAX,
            },
        );
        self.repaint_all();
        Some(handle)
    }

    /// Width/height attributes changed: reset (clear) the bitmap and return
    /// the new handle (`None` for an empty/over-budget bitmap).
    pub(crate) fn canvas_reset(&mut self, element: NodeId, width: u32, height: u32) -> Option<u32> {
        let alpha = self.canvases.get(&element).is_none_or(|e| e.alpha);
        if let Some(entry) = self.canvases.remove(&element) {
            self.services.canvas.release(entry.handle);
        }
        match self.services.canvas.create(width, height, alpha) {
            Some(handle) => {
                self.canvases.insert(
                    element,
                    CanvasEntry {
                        handle,
                        alpha,
                        revision: u64::MAX,
                    },
                );
                self.repaint_all();
                Some(handle)
            }
            None => {
                self.images.remove(&element);
                self.clear_canvas_fragments(element);
                self.repaint_all();
                None
            }
        }
    }

    /// Refresh the painting snapshots of every canvas whose surface changed
    /// since the last rendering update.
    pub(crate) fn sync_canvases(&mut self) {
        if self.canvases.is_empty() {
            return;
        }
        let mut changed: Vec<NodeId> = Vec::new();
        for (&node, entry) in &mut self.canvases {
            let revision = self.services.canvas.revision(entry.handle);
            if revision != entry.revision {
                entry.revision = revision;
                changed.push(node);
            }
        }
        if changed.is_empty() {
            return;
        }
        let (mut drawn, mut dirty) = (Vec::new(), false);
        for node in changed {
            let handle = self.canvases.get(&node).map(|e| e.handle);
            let shown = handle.is_some()
                && self.doc.is_connected(node)
                && self
                    .styles
                    .get(node)
                    .is_some_and(|style| style.is_displayed());
            let image = shown
                .then(|| {
                    handle
                        .and_then(|h| self.services.canvas.compose(h))
                        .map(|img| {
                            Arc::new(DecodedImage::raster(img.width, img.height, img.pixels))
                        })
                })
                .flatten();
            match image {
                Some(image) => {
                    self.images.insert(node, Arc::clone(&image));
                    if self.show_image(node, &image) {
                        drawn.push(Repaint {
                            node,
                            restacked: false,
                            own: true,
                        });
                    } else {
                        self.fill_canvas_fragments(node, &image);
                        dirty = true;
                    }
                }
                None => {
                    if self.images.remove(&node).is_some() {
                        self.clear_canvas_fragments(node);
                        dirty = true;
                    }
                }
            }
        }
        self.repaint(drawn);
        if dirty {
            self.repaint_all();
        }
    }

    /// Replace the image of `node`'s fragments in the current layout tree by
    /// one of the same size (a canvas or an inline `<svg>` that animates
    /// does not relayout the page). Whether it shows one.
    pub(crate) fn show_image(&mut self, node: NodeId, image: &Arc<DecodedImage>) -> bool {
        let mut any = false;
        for fragment in &mut self.layout.fragments {
            if fragment.node == Some(node)
                && let FragmentKind::Image(_) = fragment.kind
            {
                fragment.kind = FragmentKind::Image(Arc::clone(image));
                any = true;
            }
        }
        any
    }

    /// The first picture of a canvas that was laid out without one.
    fn fill_canvas_fragments(&mut self, node: NodeId, image: &Arc<DecodedImage>) {
        for fragment in &mut self.layout.fragments {
            if fragment.node == Some(node) && matches!(fragment.kind, FragmentKind::Box) {
                fragment.kind = FragmentKind::Image(Arc::clone(image));
            }
        }
    }

    fn clear_canvas_fragments(&mut self, node: NodeId) {
        for fragment in &mut self.layout.fragments {
            if fragment.node == Some(node) && matches!(fragment.kind, FragmentKind::Image(_)) {
                fragment.kind = FragmentKind::Box;
            }
        }
    }

    /// What an `<img>` or `<video>` draws on a canvas now: the loaded image
    /// (falling back to recently preloaded pixels of a detached
    /// `new Image()`), or the current video frame (never the poster).
    fn drawable(&self, element: NodeId) -> Option<ImageRef> {
        let el = self.doc.element(element)?;
        let image = if el.is("video") {
            self.videos.get(&element)?.whole_frame()?
        } else if el.is("img") {
            let detached = self.detached_images_image(element);
            match self.images.get(&element).cloned().or(detached) {
                Some(image) => image,
                None => {
                    let (source, _) = images::element_source(
                        &self.doc,
                        element,
                        &self.media,
                        self.services.style.as_ref(),
                    )?;
                    self.preloaded
                        .iter()
                        .rev()
                        .find(|(s, _)| *s == source)
                        .map(|(_, image)| image.clone())?
                }
            }
        } else {
            return None;
        };
        (image.width > 0 && image.height > 0).then_some(image)
    }

    /// Size and origin-clean flag of [`Self::image_pixels`].
    pub(crate) fn image_info(&self, element: NodeId) -> Option<(u32, u32, bool)> {
        let image = self.drawable(element)?;
        let (width, height) = self
            .natural_video_size(element)
            .unwrap_or((image.width, image.height));
        Some((width, height, image.origin_clean))
    }

    /// The size script sees a video's frames at: its pixels may not be
    /// square.
    fn natural_video_size(&self, element: NodeId) -> Option<(u32, u32)> {
        let video = self.doc.element(element)?.is("video");
        self.videos.get(&element).filter(|_| video)?.video_size()
    }

    /// Pixels of an `<img>`/`<video>` element for `drawImage`, patterns and
    /// `createImageBitmap` (premultiplied RGBA8).
    pub(crate) fn image_pixels(&self, element: NodeId) -> Option<ElementImage> {
        let image = self.drawable(element)?;
        let (width, height) = (image.width, image.height);
        let pixels = match &image.vector {
            Some(vector) => ElementPixels::Own(vector.render(width, height)?),
            None => match (&image.stored, &image.animation) {
                (Some(stored), _) => ElementPixels::Shared(stored.pixels(0)?.pixels),
                (_, Some(moving)) => ElementPixels::Shared(moving.frame_pixels_at(Instant::now())),
                _ => ElementPixels::Image(image.clone()),
            },
        };
        let (width, height, pixels) = match self.natural_video_size(element) {
            Some(size) if size != (width, height) => {
                let frame = VideoFrame {
                    width,
                    height,
                    format: PixelFormat::Rgba,
                    bt709: false,
                    timestamp_us: 0,
                    data: pixels.to_vec(),
                };
                let scaled = frame.scale(size.0, size.1).data;
                (size.0, size.1, ElementPixels::Own(scaled))
            }
            _ => (width, height, pixels),
        };
        Some(ElementImage {
            width,
            height,
            pixels,
            origin_clean: image.origin_clean,
        })
    }

    /// The picture of an `<img>` or `<canvas>` for a drag (not of vector
    /// images, which layout paints).
    pub(crate) fn drag_picture(&self, element: NodeId) -> Option<ImageRef> {
        let el = self.doc.element(element)?;
        (el.is("img") || el.is("canvas"))
            .then(|| self.drawable(element))
            .flatten()
    }

    /// Bytes held by this document's canvas bitmaps.
    pub(crate) fn canvas_bytes(&self) -> u64 {
        self.canvases
            .values()
            .map(|entry| self.services.canvas.byte_size(entry.handle) as u64)
            .sum()
    }
}

/// Re-export so `state.rs` can name the map type succinctly.
pub(crate) type CanvasMap = HashMap<NodeId, CanvasEntry>;
