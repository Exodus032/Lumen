//! Dark pages ([`LayoutTree::dark`]): the colors of a page without a dark
//! version of its own, turned while its list is built.
//!
//! Every item passes [`Builder::emit`](super::Builder), and there its colors
//! are turned by what it lies on ([`lumen_common::dark`]). Pictures, films and
//! canvases stay, icons are turned when they are drawn.
//!
//! What lies under an item is known from the surfaces painted so far
//! ([`Grounds`]), not from its ancestors: text over a picture is a sibling
//! of the picture as often as not. A patch rebuilds that state from the
//! [`Ground`]s recorded with the list.
//!
//! Nothing here runs for a page that is not turned.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

use lumen_common::dark::{
    DARK, Ground, Grounds, LIGHT, LOW, Look, Mode, NARROW, Pixels, VIVID, Way, among_ancestors,
    apply, change, chroma, ink, line, look, luminance, rgb, surface,
};
use lumen_common::display::DisplayItem;
use lumen_common::geom::{Point, Rect};
use lumen_common::image::{DecodedImage, ImageRef, VectorImage};
use lumen_common::layout::{FragmentId, LayoutTree};
use lumen_common::stored::StoredImage;
use lumen_common::style::{Color, ComputedStyle, FilterOp, GradientLayer};

/// What the background of the box being painted became.
#[derive(Clone, Copy)]
struct Own {
    rect: Rect,
    from: Color,
    to: Color,
    mode: Mode,
}

/// Under which conditions an item is painted ([`super::Builder::emit`]).
pub(super) struct Place {
    /// What the clips around it leave of everything.
    pub shown: Rect,
    /// Clipped to glyphs or to the shape of an icon: its color is ink.
    pub stencil: bool,
    /// In a filter that turns it ([`turning_filter`]).
    pub filtered: bool,
}

/// The state of a list whose page is turned.
pub(super) struct Turner {
    mode: Mode,
    grounds: Grounds,
    own: Option<Own>,
    /// The items come in the right colors.
    pub raw: bool,
    /// Alpha of the next background, without the opacity of its group.
    pub alpha: Option<u8>,
    /// A photograph lies in the background of the box being painted.
    pub photo: bool,
    /// Every surface and the item it belongs to, for the next patch.
    pub log: Vec<(u32, Ground)>,
}

fn middle(r: &Rect) -> Point {
    Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0)
}

impl Turner {
    pub fn new(mode: Mode, height: f32) -> Turner {
        Turner {
            mode,
            grounds: Grounds::new(height),
            own: None,
            raw: false,
            alpha: None,
            photo: false,
            log: Vec::new(),
        }
    }

    /// Another box or text is painted.
    pub fn enter(&mut self) {
        self.own = None;
        self.photo = false;
        self.alpha = None;
    }

    pub fn at(&self, p: Point) -> Mode {
        self.grounds
            .at(p, |g| g.image.as_ref().is_none_or(covers))
            .unwrap_or(self.mode)
    }

    pub fn under(&self, r: &Rect) -> Mode {
        self.at(middle(r))
    }

    /// Item `at` of the list is a surface.
    pub fn record(&mut self, at: u32, ground: Ground) {
        self.log.push((at, ground.clone()));
        self.grounds.push(ground);
    }

    /// Item `item` of the list was taken over from the list before.
    pub fn copied(&mut self, item: &DisplayItem) {
        match item {
            DisplayItem::PushFixed => self.grounds.fixed = Some(self.grounds.all.len()),
            DisplayItem::PopFixed => self.grounds.end_fixed(),
            _ => {}
        }
    }

    /// Turn `item`, the next one of the list (`at`).
    pub fn turn(&mut self, item: &mut DisplayItem, at: u32, place: &Place) {
        self.copied(item);
        if place.filtered || self.raw {
            return;
        }
        let mut ground = None;
        match item {
            DisplayItem::Rect { rect, color, .. } => {
                let under = self.under(rect);
                if place.stencil {
                    *color = ink(*color, under);
                    return;
                }
                let from = *color;
                let alpha = self.alpha.take().unwrap_or(from.a);
                let (to, mode) = surface(from, alpha, rect, under);
                *color = to;
                if let Some(mode) = mode {
                    self.own = Some(Own {
                        rect: *rect,
                        from,
                        to,
                        mode,
                    });
                    ground = Some((*rect, mode, None));
                }
            }
            DisplayItem::Border { rect, colors, .. } => {
                // (An outline lies outside of the box.)
                let own = self.own.filter(|o| rect.width <= o.rect.width + 0.5);
                let under = own.map_or_else(|| self.under(rect), |o| o.mode);
                *colors = colors.map(|c| match own {
                    Some(o) if rgb(o.from) == rgb(c) => Color { a: c.a, ..o.to },
                    _ => line(c, under),
                });
            }
            DisplayItem::Glyphs {
                color,
                font_size,
                glyphs,
            } => {
                if let (Some(a), Some(b)) = (glyphs.first(), glyphs.last()) {
                    let p =
                        Point::new((a.x + b.x + *font_size * 0.5) / 2.0, a.y - *font_size * 0.3);
                    *color = ink(*color, self.at(p));
                }
            }
            DisplayItem::TextStroke { run, color, .. } => {
                if let Some(a) = run.glyphs.first() {
                    *color = ink(
                        *color,
                        self.at(Point::new(a.x + 1.0, a.y - run.font_size * 0.3)),
                    );
                }
            }
            DisplayItem::TextShadow { run, color, .. } => {
                if let Some(a) = run.glyphs.first() {
                    let under = self.at(Point::new(a.x + 1.0, a.y - run.font_size * 0.3));
                    // (A halo in the color of the page; a dark one may stay.)
                    if under == Mode::Flip || under == Mode::Light && luminance(*color) > 0.5 {
                        *color = change(*color, Way::Turn);
                    }
                }
            }
            DisplayItem::Decoration(run) => {
                let p = Point::new(
                    run.x + run.width / 2.0,
                    run.baseline - run.metrics.ascent * 0.3,
                );
                let color = ink(run.color, self.at(p));
                if color != run.color {
                    Arc::make_mut(run).color = color;
                }
            }
            DisplayItem::Icon { rect, color, .. } => *color = ink(*color, self.under(rect)),
            DisplayItem::BoxShadow {
                rect,
                color,
                blur,
                inset,
                ..
            } => {
                let own = self.own.filter(|_| *inset);
                let under = own.map_or_else(|| self.under(rect), |o| o.mode);
                if *blur <= 1.0 {
                    *color = line(*color, under);
                } else if under != Mode::Keep {
                    if luminance(*color) > 0.3 && chroma(*color) < 0.1 {
                        *color = change(*color, Way::Turn);
                    } else if !*inset {
                        // The same shadow is harder to see on a dark page.
                        color.a = (u16::from(color.a) * 2).min(160).max(color.a.into()) as u8;
                    }
                }
            }
            DisplayItem::Gradient { tiling, layer, .. } => {
                let area = &tiling.area;
                let under = self.under(area);
                ground = self
                    .gradient(layer, area, under, place.stencil)
                    .map(|mode| (*area, mode, None));
            }
            DisplayItem::TiledImage { image, tiling, .. } => {
                let t = &tiling.tile;
                let drawn = Rect::new(
                    if tiling.repeat_x { tiling.area.x } else { t.x },
                    if tiling.repeat_y { tiling.area.y } else { t.y },
                    if tiling.repeat_x {
                        tiling.area.width
                    } else {
                        t.width
                    },
                    if tiling.repeat_y {
                        tiling.area.height
                    } else {
                        t.height
                    },
                );
                let under = self.under(&tiling.area);
                let seen = picture(image, &drawn, under);
                if let Some(rect) = drawn.intersection(&tiling.area) {
                    ground = seen.map(|image| (rect, Mode::Keep, image));
                }
            }
            DisplayItem::Image { rect, image, .. } => {
                let under = self.under(rect);
                ground = picture(image, rect, under).map(|image| (*rect, Mode::Keep, image));
            }
            DisplayItem::Video { rect, .. } => ground = Some((*rect, Mode::Keep, None)),
            _ => {}
        }
        if let Some((rect, mode, image)) = ground
            && !place.stencil
            && let Some(rect) = rect.intersection(&place.shown)
        {
            self.record(at, Ground { rect, mode, image });
        }
    }

    /// Turn a gradient over `area`; the mode of the surface it makes.
    fn gradient(
        &self,
        layer: &mut Arc<GradientLayer>,
        area: &Rect,
        under: Mode,
        stencil: bool,
    ) -> Option<Mode> {
        let stops = &layer.gradient.stops;
        let (mut alpha, mut y, mut strong) = (0.0, 0.0, 0.0);
        for s in stops {
            let a = f32::from(s.color.a) / 255.0;
            alpha += a;
            y += luminance(s.color) * a;
            strong += chroma(s.color) * a;
        }
        let (y, strong) = (y / alpha.max(0.001), strong / alpha.max(0.001));
        alpha /= stops.len().max(1) as f32;
        let mut all = |to: &dyn Fn(Color) -> Color| {
            let layer = Arc::make_mut(layer);
            for s in &mut layer.gradient.stops {
                s.color = to(s.color);
            }
        };
        if stencil {
            if under != Mode::Keep {
                all(&|c| ink(c, under));
            }
            return None;
        }
        let solid = alpha >= 0.6;
        // (With a photograph in the same box it belongs to that.)
        if self.photo {
            return solid.then_some(Mode::Keep);
        }
        let low = area.height <= LOW;
        let light = y >= LIGHT && (strong < VIVID || !low && y > 0.5);
        match under {
            Mode::Flip => {
                all(&|c| change(c, Way::Flip));
                solid.then_some(Mode::Flip)
            }
            Mode::Keep if light && !low && alpha >= 0.85 && area.width > 200.0 => {
                all(&|c| change(c, Way::Turn));
                Some(Mode::Light)
            }
            Mode::Keep => solid.then_some(Mode::Keep),
            Mode::Light if !solid || light => {
                all(&|c| change(c, Way::Turn));
                solid.then_some(Mode::Light)
            }
            Mode::Light if y < DARK && low && area.width <= NARROW => {
                all(&|c| change(c, Way::Flip));
                Some(Mode::Flip)
            }
            Mode::Light => Some(Mode::Keep),
        }
    }
}

// --- pictures ---------------------------------------------------------------

/// A vector image with its dark parts turned.
struct TurnedVector {
    of: Arc<dyn VectorImage>,
    how: OnceLock<Pixels>,
}

/// How large an image is drawn to see what it consists of.
const GLANCE: u32 = 48;

fn glance(image: &dyn VectorImage) -> Option<Look> {
    Some(look(&image.render(GLANCE, GLANCE)?))
}

impl TurnedVector {
    fn how(&self) -> Pixels {
        *self
            .how
            .get_or_init(|| glance(&*self.of).map_or(Pixels::Leave, |l| l.pixels()))
    }
}

impl VectorImage for TurnedVector {
    fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        let mut pixels = self.of.render(width, height)?;
        apply(&mut pixels, self.how());
        Some(pixels)
    }

    fn render_part(&self, width: u32, height: u32, part: [u32; 4]) -> Option<Vec<u8>> {
        let mut pixels = self.of.render_part(width, height, part)?;
        apply(&mut pixels, self.how());
        Some(pixels)
    }

    fn changed_since(&self, older: &dyn VectorImage, width: f32, height: f32) -> Option<Vec<Rect>> {
        let older: &TurnedVector = older.as_any()?.downcast_ref()?;
        if older.how() != self.how() {
            return None;
        }
        self.of.changed_since(&*older.of, width, height)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn byte_size(&self) -> usize {
        self.of.byte_size()
    }

    fn pixel_limit(&self) -> Option<u64> {
        self.of.pixel_limit()
    }
}

/// What is known of an image in use.
struct Known {
    of: Weak<DecodedImage>,
    /// `None` inside: it cannot be drawn.
    look: Option<Option<Look>>,
    /// Turned on a light surface, and on a dark button.
    light: Option<ImageRef>,
    flip: Option<ImageRef>,
}

thread_local! {
    static IMAGES: RefCell<HashMap<usize, Known>> = RefCell::default();
}

fn known<T>(image: &ImageRef, f: impl FnOnce(&mut Known) -> T) -> T {
    IMAGES.with_borrow_mut(|all| {
        // (The weak reference keeps the address from being used again.)
        let at = Arc::as_ptr(image) as usize;
        if !all.contains_key(&at) && all.len() % 64 == 63 {
            all.retain(|_, k| k.of.strong_count() > 0);
        }
        let k = all.entry(at).or_insert_with(|| Known {
            of: Arc::downgrade(image),
            look: None,
            light: None,
            flip: None,
        });
        f(k)
    })
}

/// `image` for a surface of `mode`, its pixels turned when they are drawn.
fn on(image: &ImageRef, mode: Mode) -> ImageRef {
    known(image, |k| {
        let slot = match mode {
            Mode::Flip => &mut k.flip,
            _ => &mut k.light,
        };
        slot.get_or_insert_with(|| {
            let forced = (mode == Mode::Flip).then_some(Pixels::Turn);
            let mut turned = DecodedImage {
                pixels: Vec::new(),
                ..DecodedImage::clone(image)
            };
            if let Some(vector) = &image.vector {
                turned.vector = Some(Arc::new(TurnedVector {
                    of: Arc::clone(vector),
                    how: forced.map_or_else(OnceLock::new, OnceLock::from),
                }));
            } else if let Some(stored) = &image.stored {
                let how = OnceLock::new();
                turned.stored = Some(Arc::new(StoredImage::derived(stored, move |pixels| {
                    let l = || forced.unwrap_or_else(|| look(pixels).pixels());
                    let how = *how.get_or_init(l);
                    apply(pixels, how);
                })));
            }
            Arc::new(turned)
        })
        .clone()
    })
}

/// Turn the picture `image`, drawn over `rect`, if it is an icon. `Some`: it
/// is a ground for what lies on it, if it is an image only as far as that
/// covers its box.
fn picture(image: &mut ImageRef, rect: &Rect, under: Mode) -> Option<Option<ImageRef>> {
    if image.animation.is_some() {
        return None;
    }
    // (Pages of a PDF file have a limit.)
    let paper = |v: &Arc<dyn VectorImage>| v.pixel_limit().is_some();
    if image.vector.as_ref().is_some_and(paper) || image.stored.as_ref().is_some_and(|s| s.opaque())
    {
        return Some(None);
    }
    if image.vector.is_some() || image.stored.is_some() {
        // (Nothing is written on small ones.)
        let ground = rect.width >= 60.0 && rect.height >= 20.0;
        let ground = ground.then(|| Some(Arc::clone(image)));
        if under != Mode::Keep {
            *image = on(image, under);
        }
        return ground;
    }
    // A canvas: clear ones lie over other things.
    let pixels = image.pixels.as_chunks::<4>().0;
    let step = (pixels.len() / 97).max(1);
    let solid = pixels.iter().step_by(step).filter(|p| p[3] > 200).count();
    (solid * step * 2 > pixels.len()).then_some(None)
}

/// Whether the picture, which may have clear parts, has few of them. Only
/// asked when something lies on it: it may have to be decoded for that.
fn covers(image: &ImageRef) -> bool {
    let seen = known(image, |k| {
        *k.look.get_or_insert_with(|| match &image.vector {
            Some(vector) => glance(&**vector),
            None => image.stored.as_ref().and_then(|stored| {
                let side = GLANCE as f32;
                Some(look(&stored.pixels(stored.level_for(side, side))?.pixels))
            }),
        })
    });
    seen.is_some_and(|l| l.clear < 0.3)
}

/// Whether a photograph is among the backgrounds of a box.
pub(super) fn has_photo(tree: &LayoutTree, style: &ComputedStyle) -> bool {
    let layers = style.background_layers.iter().map(|l| &l.url);
    layers.chain(&style.background_image).any(|url| {
        let stored = tree.css_images.get(url).and_then(|i| i.stored.as_ref());
        stored.is_some_and(|s| s.opaque())
    })
}

// --- filters ------------------------------------------------------------------

/// `invert(1) hue-rotate(180deg)`, added to a filter whose result is dark.
const TURN: [FilterOp; 2] = [FilterOp::Invert(1.0), FilterOp::HueRotate(180.0)];

/// A filter that made an icon black for a light page, now making it white
/// for a dark one.
pub(super) fn turning_filter(
    tree: &LayoutTree,
    i: u32,
    mode: Mode,
    ops: &[FilterOp],
) -> Option<Arc<[FilterOp]>> {
    let blackens = ops.iter().any(|op| match op {
        FilterOp::Invert(v) => *v >= 0.5,
        FilterOp::Brightness(v) => *v <= 0.3,
        _ => false,
    });
    let small = {
        let r = &tree.fragments[i as usize].rect;
        r.width <= 400.0 && r.height <= 200.0
    };
    (blackens && small && among_ancestors(tree, FragmentId(i), mode) == Mode::Light)
        .then(|| ops.iter().cloned().chain(TURN).collect())
}

/// Whether `ops` ends with what [`turning_filter`] added.
pub(super) fn turns(ops: &[FilterOp]) -> bool {
    ops.windows(2).any(|w| *w == TURN)
}

/// Whether the blending element `i` would vanish on a dark page: pictures on
/// white are multiplied with the page so that the white does not show.
pub(super) fn drops_blend(tree: &LayoutTree, i: u32, mode: Mode) -> bool {
    use lumen_common::layout::FragmentKind;
    use lumen_common::style::BlendMode;
    let f = &tree.fragments[i as usize];
    let darkens = matches!(
        f.style.mix_blend_mode,
        BlendMode::Multiply | BlendMode::Darken | BlendMode::ColorBurn
    );
    darkens
        && tree.fragments[i as usize..super::subtree_end(tree, i) as usize]
            .iter()
            .take(8)
            .any(|f| matches!(f.kind, FragmentKind::Image(_)) || f.style.background_image.is_some())
        && among_ancestors(tree, FragmentId(i), mode) == Mode::Light
}
