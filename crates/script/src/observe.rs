//! `ResizeObserver` and `IntersectionObserver`: what is observed and what
//! was last told of it. The page asks after a layout whether anything can
//! have changed ([`due`]); then one question to the host measures all targets
//! ([`lumen_common::sight`]), and script runs for the changed ones only.
//! The observers themselves live in the `extra` chunk; they are held by their
//! targets, whose wrappers going ([`forget`]) ends the observation.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use lumen_common::dom::{Document, Namespace, NodeId};
use lumen_common::geom::Rect;
use lumen_common::sight::{BoxSizes, Margin, Sight, SightQuery, SightRoot, SightTarget};

use crate::shared::Shared;

/// The `box` of an observation.
#[derive(Clone, Copy, PartialEq)]
pub enum BoxKind {
    Content,
    Border,
    DevicePixelContent,
}

struct SizeTarget {
    observer: u32,
    node: NodeId,
    kind: BoxKind,
    /// The size script was told; `None`: nothing yet.
    told: Option<[f32; 2]>,
    shape: bool,
}

impl SizeTarget {
    fn size(&self, s: &BoxSizes) -> [f32; 2] {
        let size = match self.kind {
            BoxKind::Content => s.content.size(),
            BoxKind::Border => s.border,
            BoxKind::DevicePixelContent => s.device,
        };
        [size.width, size.height]
    }
}

struct Seen {
    node: NodeId,
    shape: bool,
    /// The number of thresholds reached and whether it was visible, as told;
    /// `None`: nothing yet.
    told: Option<(usize, bool)>,
    /// When it was last looked at (observers with a delay only).
    at: Option<Instant>,
}

pub struct SightObserver {
    id: u32,
    root: SightRoot,
    margin: [Margin; 4],
    scroll_margin: [Margin; 4],
    thresholds: Vec<f64>,
    /// `trackVisibility` with its `delay` in ms.
    cover: Option<f64>,
    targets: Vec<Seen>,
}

impl SightObserver {
    /// `thresholds` ascend; `cover`: `trackVisibility` with its `delay`.
    pub fn new(
        id: u32,
        root: SightRoot,
        margin: [Margin; 4],
        scroll_margin: [Margin; 4],
        thresholds: Vec<f64>,
        cover: Option<f64>,
    ) -> SightObserver {
        SightObserver {
            id,
            root,
            margin,
            scroll_margin,
            thresholds,
            cover,
            targets: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct Observers {
    /// By observer, those in the order they were made; targets as observed.
    sizes: RefCell<Vec<SizeTarget>>,
    sights: RefCell<Vec<SightObserver>>,
    /// The layout and the places of boxes at the last look; `None`: look
    /// again anyway.
    sizes_at: Cell<Option<u64>>,
    sights_at: Cell<Option<u64>>,
    /// When a target whose `delay` runs may be looked at.
    waits: Cell<Option<Instant>>,
    /// Something observed is a shape inside an `<svg>`, which is laid out
    /// with the picture; or whether anything covers a target matters: every
    /// frame may change those.
    shapes: Cell<bool>,
    covers: Cell<bool>,
    /// What [`seen`] found and when, until script asks or is told, and
    /// whether it still has to be told.
    news: RefCell<(f64, Vec<f64>)>,
    waiting: Cell<bool>,
    /// The chunk holds targets outside the document.
    held: Cell<bool>,
}

impl Observers {
    pub fn has_sizes(&self) -> bool {
        !self.sizes.borrow().is_empty()
    }

    pub fn hold(&self) {
        self.held.set(true);
        self.sizes_at.set(None);
        self.sights_at.set(None);
    }

    /// Whether the targets held may go.
    pub fn looked(&self) -> bool {
        self.held.replace(false)
    }

    pub fn set_news(&self, at: f64, rows: Vec<f64>) {
        if !rows.is_empty() {
            self.waiting.set(true);
            self.news.replace((at, rows));
        }
    }

    pub fn take_news(&self) -> (f64, Vec<f64>) {
        self.news.take()
    }

    /// Script has to be told of something seen.
    pub fn has_news(&self) -> bool {
        self.waiting.get()
    }

    pub fn told(&self) {
        self.waiting.set(false);
    }

    pub fn has_shapes(&self) -> bool {
        self.shapes.get()
    }

    fn note_kinds(&self) {
        let sights = self.sights.borrow();
        let shape = |t: &Seen| t.shape;
        self.shapes.set(
            self.sizes.borrow().iter().any(|t| t.shape)
                || sights.iter().any(|o| o.targets.iter().any(shape)),
        );
        self.covers.set(sights.iter().any(|o| o.cover.is_some()));
    }

    pub fn observe_size(&self, observer: u32, node: NodeId, kind: BoxKind, shape: bool) {
        let mut sizes = self.sizes.borrow_mut();
        let own = |t: &SizeTarget| t.observer == observer && t.node == node;
        if let Some(i) = sizes.iter().position(own) {
            if sizes[i].kind == kind {
                return;
            }
            sizes.remove(i);
        }
        let at = sizes.partition_point(|t| t.observer <= observer);
        sizes.insert(
            at,
            SizeTarget {
                observer,
                node,
                kind,
                told: None,
                shape,
            },
        );
        drop(sizes);
        self.sizes_at.set(None);
        self.note_kinds();
    }

    /// `node` or, without one, all targets. Gives those it observed.
    pub fn unobserve_size(&self, observer: u32, node: Option<NodeId>) -> Vec<u32> {
        let ends = |t: &mut SizeTarget| t.observer == observer && node.is_none_or(|n| n == t.node);
        let mut sizes = self.sizes.borrow_mut();
        let gone = sizes.extract_if(.., ends);
        let gone = gone.map(|t| t.node.index() as u32).collect();
        drop(sizes);
        self.note_kinds();
        gone
    }

    /// Its targets follow with [`Self::observe_sight`].
    pub fn add(&self, observer: SightObserver) {
        let mut sights = self.sights.borrow_mut();
        let at = sights.partition_point(|o| o.id < observer.id);
        if sights.get(at).is_none_or(|o| o.id != observer.id) {
            sights.insert(at, observer);
        }
    }

    /// `false`: the observer is not known (any more), [`Self::add`] it.
    pub fn observe_sight(&self, observer: u32, node: NodeId, shape: bool) -> bool {
        let mut sights = self.sights.borrow_mut();
        let Some(o) = sights.iter_mut().find(|o| o.id == observer) else {
            return false;
        };
        if !o.targets.iter().any(|t| t.node == node) {
            o.targets.push(Seen {
                node,
                shape,
                told: None,
                at: None,
            });
            self.sights_at.set(None);
        }
        drop(sights);
        self.note_kinds();
        true
    }

    /// `node` or, without one, all targets. Gives those it observed.
    pub fn unobserve_sight(&self, observer: u32, node: Option<NodeId>) -> Vec<u32> {
        let ends = |t: &mut Seen| node.is_none_or(|n| n == t.node);
        let mut sights = self.sights.borrow_mut();
        let mut gone = Vec::new();
        if let Some(o) = sights.iter_mut().find(|o| o.id == observer) {
            gone.extend(
                o.targets
                    .extract_if(.., ends)
                    .map(|t| t.node.index() as u32),
            );
        }
        sights.retain(|o| !o.targets.is_empty());
        drop(sights);
        self.note_kinds();
        gone
    }

    /// Nothing refers to `node` any more.
    pub fn forget(&self, node: NodeId) {
        if self.sizes.borrow().is_empty() && self.sights.borrow().is_empty() {
            return;
        }
        self.sizes.borrow_mut().retain(|t| t.node != node);
        let mut sights = self.sights.borrow_mut();
        for o in sights.iter_mut() {
            o.targets.retain(|t| t.node != node);
        }
        sights.retain(|o| !o.targets.is_empty());
        drop(sights);
        self.note_kinds();
    }

    /// Whether the places of targets matter, and whether something covers
    /// them.
    pub fn watches(&self) -> (bool, bool) {
        (!self.sights.borrow().is_empty(), self.covers.get())
    }

    /// When a look is due: nothing is, while the layout, the places
    /// ([`lumen_common::script::ScriptHost::geometry_epochs`]) and the targets
    /// are those of the last one. `paints`: a frame is coming anyway; `sizes`
    /// and `sights`: of which observers.
    pub fn due(
        &self,
        (layout, places): (u64, u64),
        paints: bool,
        sizes: bool,
        sights: bool,
    ) -> Option<Instant> {
        let sizes = sizes && !self.sizes.borrow().is_empty();
        let sights = sights && !self.sights.borrow().is_empty();
        if !sizes && !sights {
            return None;
        }
        let anyway = paints && (self.shapes.get() || self.covers.get());
        if sizes && self.sizes_at.get() != Some(layout)
            || sights && self.sights_at.get() != Some(places)
            || anyway
        {
            return Some(Instant::now());
        }
        self.waits.get().filter(|_| sights)
    }
}

/// `shapes` gives, for shapes inside an `<svg>`, their box in the window
/// (`[x, y, width, height]`, empty: not rendered) and the size of their
/// bounding box.
pub type Shapes<'a> = &'a dyn Fn(NodeId) -> Vec<f64>;

/// The next step of the resize observer loop.
pub struct Resized {
    /// `[observer, node, content box (4), border box (2), device pixels (2),
    /// vertical]` per entry; empty: the loop ends.
    pub rows: Vec<f64>,
    /// The least depth of a target among them.
    pub depth: usize,
    /// Targets changed that are not deeper than the last step's.
    pub skipped: bool,
}

/// Gather the targets below `depth` whose size changed.
pub fn resized(sh: &Shared, depth: usize, shapes: Shapes<'_>) -> Resized {
    let mut out = Resized {
        rows: Vec::new(),
        depth: usize::MAX,
        skipped: false,
    };
    let nodes: Vec<NodeId> = sh.observers.sizes.borrow().iter().map(|t| t.node).collect();
    if nodes.is_empty() {
        return out;
    }
    let sizes = sh.host.borrow_mut().box_sizes(&nodes);
    let pictures: Vec<Option<Vec<f64>>> = if sh.observers.has_shapes() {
        let shaped: Vec<bool> = sh
            .observers
            .sizes
            .borrow()
            .iter()
            .map(|t| t.shape)
            .collect();
        let shaped = shaped.into_iter().zip(&nodes);
        shaped.map(|(shape, &n)| shape.then(|| shapes(n))).collect()
    } else {
        vec![None; nodes.len()]
    };
    let layout = sh.host.borrow().geometry_epochs().0;
    let mut targets = sh.observers.sizes.borrow_mut();
    for ((t, mut s), picture) in targets.iter_mut().zip(sizes).zip(pictures) {
        if let Some(&[.., w, h]) = picture.as_deref() {
            s.content = Rect::new(0.0, 0.0, w as f32, h as f32);
            (s.border, s.device) = (s.content.size(), s.content.size());
        }
        let size = t.size(&s);
        if t.told == Some(size) {
            continue;
        }
        let deep =
            sh.with_doc(|d| std::iter::successors(Some(t.node), |&n| d.flat_parent(n)).count());
        if deep <= depth {
            out.skipped = true;
            continue;
        }
        out.depth = out.depth.min(deep);
        t.told = Some(size);
        let c = s.content;
        out.rows
            .extend([f64::from(t.observer), t.node.index() as f64]);
        out.rows.extend(
            [
                c.x,
                c.y,
                c.width,
                c.height,
                s.border.width,
                s.border.height,
                s.device.width,
                s.device.height,
            ]
            .map(f64::from),
        );
        out.rows.push(f64::from(u8::from(s.vertical)));
    }
    drop(targets);
    // (Those skipped are told in the next frame.)
    let done = out.rows.is_empty() && !out.skipped;
    sh.observers.sizes_at.set(done.then_some(layout));
    out
}

fn in_svg(d: &Document, node: NodeId) -> bool {
    d.element(node)
        .is_some_and(|e| e.namespace == Namespace::Svg)
}

/// Whether the element is drawn by an `<svg>` around it, without a CSS box.
pub fn is_shape(d: &Document, node: NodeId) -> bool {
    let holds =
        |&p: &NodeId| in_svg(d, p) && d.element(p).is_none_or(|e| &*e.name != "foreignObject");
    in_svg(d, node) && d.node(node).parent().as_ref().is_some_and(holds)
}

/// The outermost `<svg>` around a shape.
fn picture_of(d: &Document, node: NodeId) -> NodeId {
    let up = |&n: &NodeId| d.node(n).parent().filter(|_| is_shape(d, n));
    std::iter::successors(Some(node), up).last().unwrap_or(node)
}

/// `rect` as four numbers.
fn numbers(r: Rect) -> [f64; 4] {
    [r.x, r.y, r.width, r.height].map(f64::from)
}

/// Look at all targets of intersection observers. Gives `[observer, node, intersecting, ratio, visible, target
/// (4), intersection (4), root known, root (4)]` per change.
pub fn seen(sh: &Shared, shapes: Shapes<'_>) -> Vec<f64> {
    let now = Instant::now();
    let observers = &sh.observers;
    let places = sh.host.borrow().geometry_epochs().1;
    observers.sights_at.set(Some(places));
    let shaped: Vec<(NodeId, Option<Rect>)> = if observers.shapes.get() {
        let nodes: Vec<NodeId> = {
            let sights = observers.sights.borrow();
            let targets = sights.iter().flat_map(|o| &o.targets);
            targets.filter(|t| t.shape).map(|t| t.node).collect()
        };
        let rect = |b: Vec<f64>| match b[..] {
            [x, y, w, h, ..] => Some(Rect::new(x as f32, y as f32, w as f32, h as f32)),
            _ => None,
        };
        nodes.into_iter().map(|n| (n, rect(shapes(n)))).collect()
    } else {
        Vec::new()
    };
    let mut rows = Vec::new();
    let mut waits: Option<Instant> = None;
    let mut sights = observers.sights.borrow_mut();
    let mut targets: Vec<SightTarget> = Vec::new();
    let mut asked: Vec<usize> = Vec::new();
    for o in sights.iter_mut() {
        targets.clear();
        asked.clear();
        for (i, t) in o.targets.iter_mut().enumerate() {
            if let Some(delay) = o.cover {
                let due =
                    t.at.map(|at| at + std::time::Duration::from_secs_f64(delay / 1000.0));
                if let Some(due) = due.filter(|&due| due > now) {
                    waits = Some(waits.map_or(due, |w| w.min(due)));
                    continue;
                }
                t.at = Some(now);
            }
            let shape = shaped.iter().find(|s| t.shape && s.0 == t.node);
            let shape = shape.and_then(|s| s.1);
            // (A shape that is not rendered has no box, nor a picture.)
            let node = match shape {
                Some(_) => sh.with_doc(|d| picture_of(d, t.node)),
                None => t.node,
            };
            targets.push(SightTarget { node, shape });
            asked.push(i);
        }
        let query = SightQuery {
            root: o.root,
            margin: o.margin,
            scroll_margin: o.scroll_margin,
            cover: o.cover.is_some(),
            targets: &targets,
        };
        let looks = sh.host.borrow_mut().sights(&query);
        for (sight, &i) in looks.iter().zip(&asked) {
            tell(o.id, &o.thresholds, &mut o.targets[i], sight, &mut rows);
        }
    }
    observers.waits.set(waits);
    rows
}

fn tell(observer: u32, thresholds: &[f64], t: &mut Seen, sight: &Sight, rows: &mut Vec<f64>) {
    let area = |r: Rect| f64::from(r.width) * f64::from(r.height);
    let whole = area(sight.target);
    let ratio = match sight.seen {
        None => 0.0,
        Some(_) if whole <= 0.0 => 1.0,
        Some(seen) => (area(seen) / whole).min(1.0),
    };
    let reached = match sight.seen {
        None => 0,
        Some(_) => thresholds.partition_point(|&t| t <= ratio),
    };
    let visible = reached > 0 && sight.clear;
    if t.told == Some((reached, visible)) {
        return;
    }
    t.told = Some((reached, visible));
    rows.extend([f64::from(observer), t.node.index() as f64]);
    rows.extend([
        f64::from(u8::from(reached > 0)),
        ratio,
        f64::from(u8::from(visible)),
    ]);
    rows.extend(numbers(sight.target));
    rows.extend(numbers(sight.seen.unwrap_or(Rect::ZERO)));
    rows.push(f64::from(u8::from(sight.root.is_some())));
    rows.extend(numbers(sight.root.unwrap_or(Rect::ZERO)));
}
